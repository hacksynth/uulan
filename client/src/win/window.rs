//! Viewer window: input capture, local (Mac-shaped) cursor, self-drawn title bar / edge toolbar + menus,
//! game mode (locked relative mouse), clipboard sync, and the connection itself,
//! which is replaced in place when a stream setting changes.

#[path = "chrome.rs"]
mod chrome;

const WM_MOUSELEAVE: u32 = 0x02A3;

use super::cursor::{Cursors, Shape};
use chrome::{Btn, TITLE_H};
use super::renderer::fit;
use super::{
    clipboard, post, CbGuard, Shared, Stream, WM_APP_CONNECTED, WM_APP_EVENTS, WM_APP_FATAL, WM_APP_HOTKEY,
    WM_APP_MENU, WM_APP_PING,
};
use crate::config::Settings;
use crate::net::{Client, Closer, Event, InputSender, SessionInfo, Stats};
use crate::session::{bye_message, SessionCtl, SessionRequest};
use uulan_core::session_ui::{self, Action, Cmd, Entry, MenuKind, Tool, Viewer};
use anyhow::{anyhow, Result};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::mpsc::Sender;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use windows::core::{w, HSTRING};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{
    AdjustWindowRectExForDpi, GetDpiForWindow, GetSystemMetricsForDpi, SetProcessDpiAwarenessContext,
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Input::*;
use windows::Win32::UI::WindowsAndMessaging::*;

pub struct Config {
    pub req: SessionRequest,
    pub ctl: SessionCtl,
    pub shared: Arc<Shared>,
    pub streams: Sender<Stream>,
}

pub struct Outcome {
    pub settings: Settings,
    pub display_id: u32,
    pub error: Option<String>,
}

// Set-1 scancodes used locally.
const SC_LCTRL: u16 = 0x1D;
const SC_RCTRL: u16 = 0xE01D;
const SC_LALT: u16 = 0x38;
const SC_RALT: u16 = 0xE038;
const SC_LSHIFT: u16 = 0x2A;
const SC_RSHIFT: u16 = 0x36;
const SC_F: u16 = 0x21;
const SC_S: u16 = 0x1F;
const SC_Q: u16 = 0x10;
const SC_M: u16 = 0x32;
const SC_G: u16 = 0x22;
const SC_T: u16 = 0x14;
const SC_O: u16 = 0x18;

fn scancode_hotkey(sc: u16) -> Option<Action> {
    let letter = match sc {
        SC_F => 'F',
        SC_G => 'G',
        SC_O => 'O',
        SC_T => 'T',
        SC_S => 'S',
        SC_M => 'M',
        SC_Q => 'Q',
        _ => return None,
    };
    session_ui::hotkey(letter)
}

const VIEW_CLASS: windows::core::PCWSTR = w!("uulan.view");
const VIDEO_CLASS: windows::core::PCWSTR = w!("uulan.video");
const BAR_CLASS: windows::core::PCWSTR = w!("uulan.bar");
const EDGE_CLASS: windows::core::PCWSTR = w!("uulan.edge");

struct Conn {
    gen: u32,
    info: SessionInfo,
    input: Arc<InputSender>,
    stats: Arc<Stats>,
    _closer: Closer,
}

struct Ui {
    /// Top-level window: our title bar on top, the video child below it.
    hwnd: HWND,
    /// Child window that holds the swap chain and takes the mouse.
    video_wnd: HWND,
    /// Notice toast (click-through).
    bar: HWND,
    /// Fullscreen edge tab / toolbar panel.
    edge: HWND,
    font: Cell<HFONT>,
    glyph_font: Cell<HFONT>,
    cap_font: Cell<HFONT>,
    /// Window is active (title text brightness).
    active: Cell<bool>,
    title_hover: Cell<Option<Btn>>,
    title_press: Cell<Option<Btn>>,
    edge_open: Cell<bool>,
    edge_hover: Cell<Option<Btn>>,
    edge_press_btn: Cell<Option<Btn>>,
    /// (cursor x, window x at press, dragging)
    edge_drag: Cell<Option<(i32, i32, bool)>>,
    edge_shape: Cell<(i32, i32)>,
    /// DWM frame set to dark (None: not set yet).
    frame_dark: Cell<Option<bool>>,
    ctl: SessionCtl,
    shared: Arc<Shared>,
    streams: Sender<Stream>,
    /// Current settings (changed from the menu).
    req: RefCell<SessionRequest>,
    /// Last request that connected, to fall back to.
    good: RefCell<SessionRequest>,
    conn: RefCell<Option<Conn>>,
    gen: Cell<u32>,
    pending: Cell<bool>,
    again: Cell<bool>,
    reverting: Cell<bool>,
    lost: RefCell<Option<String>>,
    last_auto: Cell<Option<Instant>>,
    bye: Cell<Option<u8>>,
    video: Cell<(u32, u32)>,
    buttons: Cell<u32>,
    last_mouse: Cell<Option<(u16, u16)>>,
    mods: Cell<u8>, // bit0 ctrl, bit1 alt, bit2 shift (physical, for local hotkeys)
    swallowed: RefCell<Vec<u16>>,
    saved: Cell<Option<(isize, WINDOWPLACEMENT)>>,
    cursors: RefCell<Cursors>,
    cursor_id: Cell<u32>,
    hook: Cell<HHOOK>,
    arrow: HCURSOR,
    game: Cell<bool>,
    /// Window is minimized; the host has been told to slow down.
    minimized: Cell<bool>,
    menu_open: Cell<bool>,
    clip_seq: Cell<u32>,
    clip_listening: Cell<bool>,
    bar_label: RefCell<String>,
    bar_size: Cell<(i32, i32)>,
    stats_short: RefCell<String>,
    stats_long: RefCell<String>,
    notice: RefCell<Option<(String, Instant)>>,
}

thread_local! {
    static UI: RefCell<Option<Rc<Ui>>> = const { RefCell::new(None) };
}

fn ui() -> Option<Rc<Ui>> {
    UI.with(|u| u.borrow().clone())
}

pub struct Handle {
    hwnd: HWND,
    video_wnd: HWND,
    hinst: HINSTANCE,
    cleaned: bool,
}

fn register_classes(hinst: HINSTANCE) -> bool {
    static DONE: OnceLock<bool> = OnceLock::new();
    *DONE.get_or_init(|| unsafe {
        let arrow = LoadCursorW(None, IDC_ARROW).unwrap_or_default();
        let view = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(wndproc),
            hInstance: hinst,
            hCursor: arrow,
            hbrBackground: HBRUSH(GetStockObject(BLACK_BRUSH).0),
            lpszClassName: VIEW_CLASS,
            ..Default::default()
        };
        let video = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(video_proc),
            hInstance: hinst,
            hCursor: arrow,
            hbrBackground: HBRUSH(GetStockObject(BLACK_BRUSH).0),
            lpszClassName: VIDEO_CLASS,
            ..Default::default()
        };
        let bar = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(bar_proc),
            hInstance: hinst,
            hCursor: arrow,
            lpszClassName: BAR_CLASS,
            ..Default::default()
        };
        let edge = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(edge_proc),
            hInstance: hinst,
            hCursor: arrow,
            lpszClassName: EDGE_CLASS,
            ..Default::default()
        };
        RegisterClassExW(&view) != 0
            && RegisterClassExW(&video) != 0
            && RegisterClassExW(&bar) != 0
            && RegisterClassExW(&edge) != 0
    })
}

fn make_font(scale: f32) -> HFONT {
    unsafe {
        CreateFontW(
            -(13.5 * scale) as i32,
            0,
            0,
            0,
            FW_NORMAL.0 as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET.0 as u32,
            OUT_DEFAULT_PRECIS.0 as u32,
            CLIP_DEFAULT_PRECIS.0 as u32,
            CLEARTYPE_QUALITY.0 as u32,
            (DEFAULT_PITCH.0 | FF_SWISS.0) as u32,
            w!("Microsoft YaHei UI"),
        )
    }
}

pub fn create(cfg: Config, client: Client) -> Result<Handle> {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let hinst: HINSTANCE = GetModuleHandleW(None)?.into();
        if !register_classes(hinst) {
            return Err(anyhow!("RegisterClassExW failed"));
        }
        let arrow = LoadCursorW(None, IDC_ARROW)?;
        let video = (client.info.width, client.info.height);
        // WS_OVERLAPPEDWINDOW keeps the resize frame, snap and shadow; the caption itself is
        // removed in WM_NCCALCSIZE and drawn by us (with the toolbar in it).
        let style = WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN;
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            VIEW_CLASS,
            &HSTRING::from(format!("uulan — {}", client.info.host_name)),
            style,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            800,
            600,
            None,
            None,
            hinst,
            None,
        )?;
        let video_wnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            VIDEO_CLASS,
            w!(""),
            WS_CHILD | WS_VISIBLE | WS_CLIPSIBLINGS,
            0,
            0,
            10,
            10,
            hwnd,
            None,
            hinst,
            None,
        )?;
        // Notice toast: an owned, non-activating, click-through popup above the video.
        let bar = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED | WS_EX_TRANSPARENT,
            BAR_CLASS,
            w!(""),
            WS_POPUP,
            0,
            0,
            10,
            10,
            hwnd,
            None,
            hinst,
            None,
        )?;
        let _ = SetLayeredWindowAttributes(bar, COLORREF(0), 230, LWA_ALPHA);
        // Fullscreen edge tab / toolbar panel.
        let edge = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED,
            EDGE_CLASS,
            w!(""),
            WS_POPUP,
            0,
            0,
            10,
            10,
            hwnd,
            None,
            hinst,
            None,
        )?;
        let _ = SetLayeredWindowAttributes(edge, COLORREF(0), 238, LWA_ALPHA);
        let dpi = GetDpiForWindow(hwnd).max(96);
        let scale = dpi as f32 / 96.0;

        let req = cfg.req;
        let ui = Rc::new(Ui {
            hwnd,
            video_wnd,
            bar,
            edge,
            font: Cell::new(make_font(scale)),
            glyph_font: Cell::new(chrome::make_glyph_font(16.0 * scale)),
            cap_font: Cell::new(chrome::make_glyph_font(10.0 * scale)),
            active: Cell::new(true),
            title_hover: Cell::new(None),
            title_press: Cell::new(None),
            edge_open: Cell::new(false),
            edge_hover: Cell::new(None),
            edge_press_btn: Cell::new(None),
            edge_drag: Cell::new(None),
            edge_shape: Cell::new((0, 0)),
            frame_dark: Cell::new(None),
            ctl: cfg.ctl,
            shared: cfg.shared,
            streams: cfg.streams,
            good: RefCell::new(req.clone()),
            req: RefCell::new(req),
            conn: RefCell::new(None),
            gen: Cell::new(1),
            pending: Cell::new(false),
            again: Cell::new(false),
            reverting: Cell::new(false),
            lost: RefCell::new(None),
            last_auto: Cell::new(None),
            bye: Cell::new(None),
            video: Cell::new(video),
            buttons: Cell::new(0),
            last_mouse: Cell::new(None),
            mods: Cell::new(0),
            swallowed: RefCell::new(Vec::new()),
            saved: Cell::new(None),
            cursors: RefCell::new(Cursors::default()),
            cursor_id: Cell::new(0),
            hook: Cell::new(HHOOK::default()),
            arrow,
            game: Cell::new(false),
            minimized: Cell::new(false),
            menu_open: Cell::new(false),
            clip_seq: Cell::new(clipboard::sequence()),
            clip_listening: Cell::new(false),
            bar_label: RefCell::new(String::new()),
            bar_size: Cell::new((0, 0)),
            stats_short: RefCell::new(String::new()),
            stats_long: RefCell::new(String::new()),
            notice: RefCell::new(None),
        });
        UI.with(|u| *u.borrow_mut() = Some(ui.clone()));

        // Initial size: the video at 1:1 under the title bar if it fits, else 90% of the work area.
        let mon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTOPRIMARY);
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(mon, &mut mi);
        let work = mi.rcWork;
        let (ww, wh) = ((work.right - work.left) as u32, (work.bottom - work.top) as u32);
        let th = (TITLE_H * scale).round() as u32;
        let max = ((ww as f32 * 0.9) as u32, ((wh as f32 * 0.9) as u32).saturating_sub(th));
        let (cw, ch) = if video.0 <= max.0 && video.1 <= max.1 {
            video
        } else {
            let r = fit(max, video);
            ((r.right - r.left) as u32, (r.bottom - r.top) as u32)
        };
        let mut rc = RECT { left: 0, top: 0, right: cw as i32, bottom: (ch + th) as i32 };
        let _ = AdjustWindowRectExForDpi(&mut rc, WS_OVERLAPPEDWINDOW, false, WINDOW_EX_STYLE(0), dpi);
        // No caption or top frame: the client starts at the window's top edge.
        let (w, h) = (rc.right - rc.left, rc.bottom);
        let x = work.left + ((ww as i32 - w) / 2).max(0);
        let y = work.top + ((wh as i32 - h) / 2).max(0);
        let _ = SetWindowPos(hwnd, None, x, y, w, h, SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED);
        ui.layout();
        let (cw, ch) = ui.client_size();
        ui.shared.set_size(cw, ch);

        SetTimer(hwnd, 1, 1000, None);
        SetTimer(hwnd, 2, 200, None);
        ui.install(client, 1);
        Ok(Handle { hwnd, video_wnd, hinst, cleaned: false })
    }
}

impl Handle {
    /// The child window the swap chain belongs to.
    pub fn video_hwnd(&self) -> HWND {
        self.video_wnd
    }

    pub fn hwnd_raw(&self) -> isize {
        self.hwnd.0 as isize
    }

    /// Shows the window, applies initial fullscreen/toolbar state, and installs the low-level
    /// keyboard hook right before entering the message loop (never before Renderer::new).
    pub fn show_and_hook(&self) -> Result<()> {
        let ui = ui().expect("ui state");
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_SHOW);
            if ui.req.borrow().settings.fullscreen {
                ui.toggle_fullscreen();
            }
            ui.update_bar();
            super::log_crumb("show_window_ok");
            let hook = SetWindowsHookExW(WH_KEYBOARD_LL, Some(kb_hook), self.hinst, 0)?;
            ui.hook.set(hook);
            super::log_crumb("kb_hook_ok");
        }
        Ok(())
    }

    fn cleanup(&mut self) -> Option<Outcome> {
        if self.cleaned {
            return None;
        }
        self.cleaned = true;
        let ui = ui()?;
        unsafe {
            if !ui.hook.get().is_invalid() {
                let _ = UnhookWindowsHookEx(ui.hook.get());
                ui.hook.set(HHOOK::default());
            }
            if GetCapture() == self.hwnd {
                let _ = ReleaseCapture();
            }
            let _ = ClipCursor(None);
            let _ = DeleteObject(ui.font.get());
            let _ = DeleteObject(ui.glyph_font.get());
            let _ = DeleteObject(ui.cap_font.get());
        }
        if let Some(c) = ui.conn.borrow_mut().take() {
            c.input.release_all();
        }
        let r = ui.req.borrow();
        let out = Outcome {
            settings: r.settings.clone(),
            display_id: r.display_id,
            error: ui.shared.fatal.lock().unwrap().take(),
        };
        drop(r);
        UI.with(|u| *u.borrow_mut() = None);
        Some(out)
    }

    pub fn message_loop(mut self) -> Outcome {
        super::HB_UI.store(crate::net::now_us(), Relaxed);
        unsafe {
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        self.cleanup().expect("ui state")
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        if !self.cleaned {
            unsafe {
                if IsWindow(self.hwnd).as_bool() {
                    let _ = DestroyWindow(self.hwnd);
                }
            }
            let _ = self.cleanup();
        }
    }
}

fn lo(l: LPARAM) -> i32 {
    (l.0 & 0xFFFF) as i16 as i32
}
fn hi(l: LPARAM) -> i32 {
    ((l.0 >> 16) & 0xFFFF) as i16 as i32
}

fn add_item(menu: HMENU, flags: MENU_ITEM_FLAGS, id: usize, text: &str) {
    unsafe {
        let _ = AppendMenuW(menu, flags, id, &HSTRING::from(text));
    }
}

fn add_sub(menu: HMENU, sub: HMENU, text: &str) {
    unsafe {
        let _ = AppendMenuW(menu, MF_POPUP, sub.0 as usize, &HSTRING::from(text));
    }
}

unsafe fn populate_menu(menu: HMENU, entries: &[Entry]) {
    for e in entries {
        match e {
            Entry::Separator => add_item(menu, MF_SEPARATOR, 0, ""),
            Entry::Sub { label, items } => {
                if let Ok(sub) = CreatePopupMenu() {
                    populate_menu(sub, items);
                    add_sub(menu, sub, label);
                }
            }
            Entry::Item { label, cmd, checked, enabled, keys } => {
                let mut flags = MF_STRING;
                if *checked {
                    flags |= MF_CHECKED;
                }
                if !*enabled {
                    flags |= MF_GRAYED;
                }
                let text = match keys {
                    Some(k) => format!("{label}\t{k}"),
                    None => label.clone(),
                };
                let id = cmd.map_or(0, |c| c.id() as usize);
                add_item(menu, flags, id, &text);
            }
        }
    }
}

impl Ui {
    // ---- connection -------------------------------------------------------------

    /// Tells the host how many physical pixels the video gets, so it can shrink the stream (same aspect).
    fn send_viewport(&self) {
        if self.minimized.get() {
            return;
        }
        let (w, h) = self.client_size();
        if w >= 64 && h >= 64 {
            if let Some(i) = self.input() {
                i.viewport(w, h);
            }
        }
    }

    fn input(&self) -> Option<Arc<InputSender>> {
        self.conn.borrow().as_ref().map(|c| c.input.clone())
    }

    fn install(&self, client: Client, gen: u32) {
        let Client { info, input, stats, audio, frames, events, closer } = client;
        {
            let shared = self.shared.clone();
            let hwnd = self.hwnd.0 as isize;
            let _ = std::thread::Builder::new().name("events".into()).spawn(move || {
                while let Ok(ev) = events.recv() {
                    shared.events.lock().unwrap().push_back((gen, ev));
                    post(hwnd, WM_APP_EVENTS, 0);
                }
            });
        }
        // Ctrl<->Command only applies to a Mac host.
        input.swap_ctrl_cmd.store(
            self.req.borrow().settings.swap_ctrl_cmd && info.host_os == crate::proto::OS_MAC,
            Relaxed,
        );
        let _ = self.streams.send(Stream {
            frames,
            video: (info.width, info.height),
            hevc: info.hevc,
            fps: info.fps,
            stats: stats.clone(),
            input: input.clone(),
        });
        *self.shared.audio.lock().unwrap() = info.audio.then_some(audio);
        if info.clipboard != self.clip_listening.get() {
            clipboard::listen(self.hwnd, info.clipboard);
            self.clip_listening.set(info.clipboard);
            self.clip_seq.set(clipboard::sequence());
        }
        self.video.set((info.width, info.height));
        {
            let mut r = self.req.borrow_mut();
            r.display_id = info.display_id;
            if let Some(d) = info.display() {
                r.native = Some((d.width as u32, d.height as u32));
            }
        }
        self.bye.set(None);
        self.last_mouse.set(None);
        *self.conn.borrow_mut() = Some(Conn { gen, info, input, stats, _closer: closer });
        self.refresh_cursor();
        self.update_title();
        self.update_bar();
    }

    fn drop_conn(&self) {
        if let Some(c) = self.conn.borrow_mut().take() {
            c.input.release_all();
        }
        *self.shared.audio.lock().unwrap() = None;
        self.buttons.set(0);
    }

    fn start_connect(&self, tries: u32) {
        let req = self.req.borrow().clone();
        let mut params = req.params(self.game.get());
        let (w, h) = self.client_size();
        if !self.minimized.get() && w >= 64 && h >= 64 {
            params.viewport = Some((w.min(u16::MAX as u32) as u16, h.min(u16::MAX as u32) as u16));
        }
        let gen = self.gen.get() + 1;
        self.gen.set(gen);
        self.pending.set(true);
        let shared = self.shared.clone();
        let hwnd = self.hwnd.0 as isize;
        let _ = std::thread::Builder::new().name("connect".into()).spawn(move || {
            let mut result = Err(String::from("cancelled"));
            for i in 0..tries {
                if i > 0 {
                    std::thread::sleep(Duration::from_millis(1000));
                }
                if shared.quit.load(Relaxed) {
                    break;
                }
                match crate::net::connect(&req.addr, req.port, &params) {
                    Ok(c) => {
                        result = Ok(c);
                        break;
                    }
                    Err(e) => {
                        let msg = format!("{e:#}");
                        let permanent = msg.contains("密码") || msg.contains("版本");
                        result = Err(msg);
                        if permanent {
                            break;
                        }
                    }
                }
            }
            *shared.connected.lock().unwrap() = Some((gen, result));
            post(hwnd, WM_APP_CONNECTED, 0);
        });
    }

    /// Applies changed stream settings: the host restarts capture/encoding with them.
    fn reconnect(&self) {
        if self.pending.get() {
            self.again.set(true);
            return;
        }
        self.drop_conn();
        self.set_notice("正在应用新设置…");
        self.start_connect(1);
    }

    fn on_connected(&self) {
        let Some((gen, result)) = self.shared.connected.lock().unwrap().take() else { return };
        if gen != self.gen.get() {
            return;
        }
        self.pending.set(false);
        match result {
            Ok(client) => {
                if self.again.replace(false) {
                    drop(client);
                    self.start_connect(1);
                    return;
                }
                self.install(client, gen);
                self.send_viewport();
                *self.good.borrow_mut() = self.req.borrow().clone();
                *self.lost.borrow_mut() = None;
                if self.reverting.replace(false) {
                    self.set_notice("新设置无法生效，已恢复原设置");
                } else if self.notice.borrow().as_ref().is_some_and(|(n, _)| n.starts_with("正在") || n.starts_with("连接中断")) {
                    self.clear_notice();
                }
            }
            Err(e) => {
                if let Some(why) = self.lost.borrow_mut().take() {
                    return self.fail(format!("连接已断开：{why}\n重连失败：{e}"));
                }
                if self.reverting.get() {
                    return self.fail(format!("无法重新连接：{e}"));
                }
                self.set_notice(&format!("切换失败：{e}"));
                {
                    // Back to the stream settings that worked; keep local toggles.
                    let good = self.good.borrow();
                    let mut r = self.req.borrow_mut();
                    r.display_id = good.display_id;
                    r.native = good.native;
                    r.size_override = good.size_override;
                    r.bitrate_override = good.bitrate_override;
                    let (g, s) = (&good.settings, &mut r.settings);
                    s.resolution = g.resolution;
                    s.fps = g.fps;
                    s.quality = g.quality;
                    s.custom_mbps = g.custom_mbps;
                    s.codec = g.codec;
                    s.audio = g.audio;
                    s.clipboard = g.clipboard;
                    s.cursor_in_video = g.cursor_in_video;
                }
                self.reverting.set(true);
                self.start_connect(2);
            }
        }
    }

    fn connection_lost(&self, why: String) {
        if let Some(code) = self.bye.take() {
            return self.fail(bye_message(code).to_string());
        }
        // A network hiccup or the Mac restarting capture: reconnect in place, but not in a loop.
        let now = Instant::now();
        if self.last_auto.get().is_some_and(|t| now - t < Duration::from_secs(10)) {
            return self.fail(format!("连接已断开：{why}"));
        }
        self.last_auto.set(Some(now));
        self.drop_conn();
        *self.lost.borrow_mut() = Some(why);
        self.set_notice("连接中断，正在重连…");
        self.start_connect(3);
    }

    fn fail(&self, msg: String) {
        *self.shared.fatal.lock().unwrap() = Some(msg);
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }

    fn handle_events(&self) {
        let events: Vec<(u32, Event)> = self.shared.events.lock().unwrap().drain(..).collect();
        for (gen, ev) in events {
            if self.conn.borrow().as_ref().map(|c| c.gen) != Some(gen) {
                continue; // from a connection we already replaced
            }
            match ev {
                Event::CursorShape { id, hot_x, hot_y, w, h, bgra } => {
                    self.cursors.borrow_mut().add(
                        id,
                        Shape { w: w as u32, h: h as u32, hot_x: hot_x as u32, hot_y: hot_y as u32, bgra },
                    );
                    self.cursor_id.set(id);
                    self.refresh_cursor();
                }
                Event::CursorSet(id) => {
                    if self.cursors.borrow().has(id) {
                        self.cursor_id.set(id);
                        self.refresh_cursor();
                    }
                }
                Event::Clipboard(text) => {
                    if let Some(seq) = clipboard::set_text(self.hwnd, &text) {
                        self.clip_seq.set(seq);
                    }
                }
                Event::StreamTargets { .. } => {
                    // Live target_fps / target_kbps are already stored atomically on Stats by tcp-rx.
                }
                Event::Bye(code) => self.bye.set(Some(code)),
                Event::Disconnected(why) => {
                    self.connection_lost(why);
                    return;
                }
            }
        }
    }

    fn on_clipboard_update(&self) {
        let seq = clipboard::sequence();
        if seq == self.clip_seq.get() {
            return; // our own write
        }
        self.clip_seq.set(seq);
        let enabled = self.conn.borrow().as_ref().is_some_and(|c| c.info.clipboard);
        if enabled {
            if let (Some(text), Some(input)) = (clipboard::get_text(self.hwnd), self.input()) {
                if !text.is_empty() {
                    input.clipboard(&text);
                }
            }
        }
    }

    // ---- geometry, cursor, mouse ------------------------------------------------

    /// The video area (the child window below the title bar).
    fn client_size(&self) -> (u32, u32) {
        let mut rc = RECT::default();
        unsafe {
            let _ = GetClientRect(self.video_wnd, &mut rc);
        }
        ((rc.right - rc.left).max(0) as u32, (rc.bottom - rc.top).max(0) as u32)
    }

    fn scale(&self) -> f32 {
        unsafe { GetDpiForWindow(self.hwnd).max(96) as f32 / 96.0 }
    }

    /// Client pixel -> normalized 0..65535 over the letterboxed video.
    fn map(&self, x: i32, y: i32) -> (u16, u16) {
        let r = fit(self.client_size(), self.video.get());
        let w = (r.right - r.left - 1).max(1) as i64;
        let h = (r.bottom - r.top - 1).max(1) as i64;
        let nx = ((x - r.left) as i64 * 65535 / w).clamp(0, 65535);
        let ny = ((y - r.top) as i64 * 65535 / h).clamp(0, 65535);
        (nx as u16, ny as u16)
    }

    fn cursor_scale(&self) -> f32 {
        let r = fit(self.client_size(), self.video.get());
        (r.right - r.left) as f32 / self.video.get().0.max(1) as f32
    }

    fn current_cursor(&self) -> HCURSOR {
        if self.game.get() || self.req.borrow().settings.cursor_in_video {
            return HCURSOR::default(); // hidden: the cursor is in the video
        }
        let id = self.cursor_id.get();
        if id == 0 {
            return self.arrow;
        }
        self.cursors.borrow_mut().get(id, self.cursor_scale()).unwrap_or(self.arrow)
    }

    fn cursor_inside(&self) -> bool {
        unsafe {
            let mut p = POINT::default();
            if GetCursorPos(&mut p).is_err() || GetForegroundWindow() != self.hwnd {
                return false;
            }
            let _ = ScreenToClient(self.video_wnd, &mut p);
            let (w, h) = self.client_size();
            p.x >= 0 && p.y >= 0 && (p.x as u32) < w && (p.y as u32) < h
        }
    }

    fn refresh_cursor(&self) {
        if self.cursor_inside() {
            unsafe {
                SetCursor(self.current_cursor());
            }
        }
    }

    fn button(&self, b: u8, down: bool, l: LPARAM) {
        let bit = 1u32 << b;
        let before = self.buttons.get();
        if down {
            if before == 0 {
                unsafe {
                    SetCapture(self.video_wnd);
                }
            }
            self.buttons.set(before | bit);
        } else {
            if before & bit == 0 {
                return; // press happened outside our window
            }
            self.buttons.set(before & !bit);
        }
        if let Some(input) = self.input() {
            if self.game.get() {
                input.mouse_button_here(b, down);
            } else {
                let (x, y) = self.map(lo(l), hi(l));
                self.last_mouse.set(Some((x, y)));
                input.mouse_button(b, down, x, y);
            }
        }
        if !down && self.buttons.get() == 0 {
            unsafe {
                let _ = ReleaseCapture();
            }
        }
    }

    fn focus_lost(&self) {
        unsafe {
            if GetCapture() == self.video_wnd {
                let _ = ReleaseCapture();
            }
        }
        self.buttons.set(0);
        self.last_mouse.set(None);
        self.mods.set(0);
        self.swallowed.borrow_mut().clear();
        if let Some(i) = self.input() {
            i.release_all();
        }
        if self.game.get() {
            unsafe {
                let _ = ClipCursor(None);
            }
        }
    }

    // ---- game mode --------------------------------------------------------------

    fn clip(&self) {
        unsafe {
            if !self.game.get() || GetForegroundWindow() != self.hwnd || IsIconic(self.hwnd).as_bool() {
                return;
            }
            let mut rc = RECT::default();
            let _ = GetClientRect(self.video_wnd, &mut rc);
            let mut tl = POINT { x: rc.left, y: rc.top };
            let mut br = POINT { x: rc.right, y: rc.bottom };
            let _ = ClientToScreen(self.video_wnd, &mut tl);
            let _ = ClientToScreen(self.video_wnd, &mut br);
            let r = RECT { left: tl.x, top: tl.y, right: br.x, bottom: br.y };
            let _ = ClipCursor(Some(&r));
        }
    }

    fn toggle_game(&self) {
        let on = !self.game.get();
        self.game.set(on);
        unsafe {
            let rid = RAWINPUTDEVICE {
                usUsagePage: 1, // generic desktop
                usUsage: 2,     // mouse
                dwFlags: if on { RAWINPUTDEVICE_FLAGS(0) } else { RIDEV_REMOVE },
                hwndTarget: if on { self.hwnd } else { HWND::default() },
            };
            let _ = RegisterRawInputDevices(&[rid], std::mem::size_of::<RAWINPUTDEVICE>() as u32);
            if on {
                self.clip();
            } else {
                let _ = ClipCursor(None);
            }
        }
        // The local cursor is hidden in game mode, so the Mac draws it into the video.
        if !self.req.borrow().settings.cursor_in_video {
            self.reconnect();
        }
        self.refresh_cursor();
        self.set_notice(if on {
            "游戏模式：鼠标已锁定，Ctrl+Alt+Shift+G 退出"
        } else {
            "已退出游戏模式"
        });
    }

    fn on_raw_input(&self, l: LPARAM) {
        if !self.game.get() {
            return;
        }
        unsafe {
            let mut raw: RAWINPUT = std::mem::zeroed();
            let mut size = std::mem::size_of::<RAWINPUT>() as u32;
            let n = GetRawInputData(
                HRAWINPUT(l.0 as *mut _),
                RID_INPUT,
                Some(&mut raw as *mut _ as *mut _),
                &mut size,
                std::mem::size_of::<RAWINPUTHEADER>() as u32,
            );
            if n == u32::MAX || raw.header.dwType != RIM_TYPEMOUSE.0 {
                return;
            }
            let m = raw.data.mouse;
            if m.usFlags.0 & MOUSE_MOVE_ABSOLUTE.0 == 0 && (m.lLastX != 0 || m.lLastY != 0) {
                if let Some(i) = self.input() {
                    i.mouse_relative(m.lLastX, m.lLastY);
                }
            }
        }
    }

    // ---- window state -----------------------------------------------------------

    fn fullscreen(&self) -> bool {
        let s = self.saved.take();
        let on = s.is_some();
        self.saved.set(s);
        on
    }

    fn toggle_fullscreen(&self) {
        unsafe {
            let hwnd = self.hwnd;
            match self.saved.take() {
                None => {
                    let mut wp = WINDOWPLACEMENT { length: std::mem::size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
                    let _ = GetWindowPlacement(hwnd, &mut wp);
                    let style = GetWindowLongPtrW(hwnd, GWL_STYLE);
                    self.saved.set(Some((style, wp)));
                    let mon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
                    let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
                    let _ = GetMonitorInfoW(mon, &mut mi);
                    let r = mi.rcMonitor;
                    SetWindowLongPtrW(hwnd, GWL_STYLE, (WS_POPUP | WS_VISIBLE).0 as isize);
                    let _ = SetWindowPos(
                        hwnd,
                        HWND_TOP,
                        r.left,
                        r.top,
                        r.right - r.left,
                        r.bottom - r.top,
                        SWP_FRAMECHANGED | SWP_NOOWNERZORDER,
                    );
                }
                Some((style, wp)) => {
                    SetWindowLongPtrW(hwnd, GWL_STYLE, style);
                    let _ = SetWindowPlacement(hwnd, &wp);
                    let _ = SetWindowPos(
                        hwnd,
                        None,
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOOWNERZORDER | SWP_FRAMECHANGED,
                    );
                }
            }
        }
        self.req.borrow_mut().settings.fullscreen = self.fullscreen();
        self.edge_open.set(false);
        self.edge_shape.set((0, 0));
        self.layout();
        self.clip();
        self.update_bar();
    }

    fn minimize(&self) {
        if self.fullscreen() {
            self.toggle_fullscreen();
        }
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_MINIMIZE);
        }
    }

    // ---- stats, title, toolbar --------------------------------------------------

    /// Once a second: take the stats of the last interval.
    fn tick_stats(&self) {
        let conn = self.conn.borrow();
        let Some(c) = conn.as_ref() else { return };
        let s = c.stats.take();
        let i = &c.info;
        let codec = if i.hevc { "HEVC" } else { "H.264" };
        let ss = self.shared.stream_size.load(Relaxed);
        let (sw, sh) = if ss != 0 { ((ss >> 32) as u32, ss as u32) } else { (i.width, i.height) };
        let mbps = s.bytes as f64 * 8.0 / 1e6;
        let tgt_fps = if s.target_fps > 0 { s.target_fps } else { i.fps };
        let tgt_mbps = (if s.target_kbps > 0 { s.target_kbps } else { i.bitrate_kbps }) as f64 / 1000.0;
        let fps_tag = if tgt_fps != i.fps {
            format!("{}/{} fps", s.rendered, tgt_fps)
        } else {
            format!("{} fps", s.rendered)
        };
        *self.stats_short.borrow_mut() = format!(
            "{}×{} {}  ·  {}  ·  延迟 {:.0} ms  ·  {:.0} Mbit/s",
            sw, sh, codec, fps_tag, s.latency_avg_ms, mbps
        );
        *self.stats_long.borrow_mut() = format!(
            "{}x{} {}  |  {}/{} fps  {:.0}/{:.0} Mbit/s  |  延迟 {:.1} ms (传输 {:.1}, 排队 {:.1}, 解码 {:.1}, 呈现 {:.1})  rtt {:.1} ms  |  重传 {} 丢帧 {}{}",
            i.width,
            i.height,
            codec,
            s.rendered,
            tgt_fps,
            mbps,
            tgt_mbps,
            s.latency_avg_ms,
            s.net_avg_ms,
            s.queue_avg_ms,
            s.decode_avg_ms,
            s.present_avg_ms,
            s.rtt_ms,
            s.nacks,
            s.dropped,
            if self.shared.tearing.load(Relaxed) { "" } else { "  [no tearing support]" },
        );
    }

    fn host_name(&self) -> String {
        match self.conn.borrow().as_ref() {
            Some(c) => c.info.host_name.clone(),
            None => self.req.borrow().addr.clone(),
        }
    }

    /// Taskbar / Alt-Tab text; the stats live in the title bar we draw.
    fn update_title(&self) {
        let title = format!("uulan — {}", self.host_name());
        unsafe {
            let _ = SetWindowTextW(self.hwnd, &HSTRING::from(title));
        }
    }

    fn set_notice(&self, s: &str) {
        *self.notice.borrow_mut() = Some((s.to_string(), Instant::now()));
        self.update_bar();
    }

    fn clear_notice(&self) {
        *self.notice.borrow_mut() = None;
        self.update_bar();
    }

    /// Title bar, fullscreen edge tab and notice toast.
    fn update_bar(&self) {
        self.invalidate_title();
        self.update_edge();
        self.update_toast();
    }

    // ---- menu -------------------------------------------------------------------

    fn ui_stream(&self) -> Option<session_ui::Stream> {
        let dec = self.shared.decoder_name.lock().unwrap().clone();
        let dec = (!dec.is_empty()).then_some(dec);
        self.conn.borrow().as_ref().map(|c| session_ui::Stream::from_info(&c.info, dec))
    }

    fn with_ui_state<R>(&self, f: impl FnOnce(&session_ui::State<'_>) -> R) -> R {
        let req = self.req.borrow();
        let stream = self.ui_stream();
        let st = session_ui::State {
            viewer: Viewer::Windows,
            settings: &req.settings,
            stream: stream.as_ref(),
            resolution_overridden: req.size_override.is_some(),
            hevc_available: req.hevc_available,
            fullscreen: self.fullscreen(),
            game: self.game.get(),
        };
        f(&st)
    }

    /// Hotkey / legacy entry: the full menu under the "more" button (or the edge tab).
    fn open_menu(&self) {
        let anchor = if self.fullscreen() {
            let mut r = RECT::default();
            unsafe {
                if IsWindowVisible(self.edge).as_bool() {
                    let _ = GetWindowRect(self.edge, &mut r);
                } else {
                    let _ = GetWindowRect(self.hwnd, &mut r);
                    r.left += (r.right - r.left) / 2;
                    r.bottom = r.top;
                }
            }
            r
        } else {
            self.title_button_rect(Btn::Tool(Tool::More))
        };
        self.popup_menu(MenuKind::Full, POINT { x: anchor.left, y: anchor.bottom + 2 });
    }

    fn build_menu(&self, kind: MenuKind) -> Option<HMENU> {
        let entries = self.with_ui_state(|st| session_ui::menu(kind, st));
        unsafe {
            let menu = CreatePopupMenu().ok()?;
            populate_menu(menu, &entries);
            Some(menu)
        }
    }

    fn popup_menu(&self, kind: MenuKind, pt: POINT) {
        let Some(menu) = self.build_menu(kind) else { return };
        unsafe {
            // Keys typed while the menu is open belong to the menu, not the remote host.
            self.menu_open.set(true);
            self.focus_lost();
            let _ = SetForegroundWindow(self.hwnd);
            let cmd = TrackPopupMenu(
                menu,
                TPM_RETURNCMD | TPM_NONOTIFY | TPM_LEFTALIGN | TPM_TOPALIGN,
                pt.x,
                pt.y,
                0,
                self.hwnd,
                None,
            )
            .0 as u32;
            let _ = PostMessageW(self.hwnd, WM_NULL, WPARAM(0), LPARAM(0));
            self.menu_open.set(false);
            let _ = DestroyMenu(menu);
            self.clip();
            if let Some(c) = Cmd::from_id(cmd) {
                self.run_cmd(c);
            }
        }
    }

    fn run_cmd(&self, cmd: Cmd) {
        let conn_info = self.conn.borrow().as_ref().map(|c| (c.info.host_os, c.info.displays.clone()));
        let mut reconnect = false;
        {
            let mut r = self.req.borrow_mut();
            if let Some(need_reconnect) = session_ui::apply(cmd, &mut r.settings, self.game.get()) {
                reconnect = need_reconnect;
                match cmd {
                    Cmd::Resolution(_) => r.size_override = None,
                    Cmd::Quality(_) => r.bitrate_override = None,
                    Cmd::SwapCtrlCmd => {
                        if let Some(c) = self.conn.borrow().as_ref() {
                            c.input.release_all();
                            c.input
                                .swap_ctrl_cmd
                                .store(r.settings.swap_ctrl_cmd && c.info.host_os == crate::proto::OS_MAC, Relaxed);
                        }
                    }
                    Cmd::Vsync => self.shared.vsync.store(r.settings.vsync, Relaxed),
                    _ => {}
                }
            } else if let Cmd::Display(k) = cmd {
                if let Some((_, displays)) = &conn_info {
                    if let Some(d) = displays.get(k) {
                        if r.display_id != d.id {
                            r.display_id = d.id;
                            r.native = Some((d.width as u32, d.height as u32));
                            reconnect = true;
                        }
                    }
                }
            }
        }
        match cmd {
            Cmd::Fullscreen => self.toggle_fullscreen(),
            Cmd::Game => self.toggle_game(),
            Cmd::Minimize => self.minimize(),
            Cmd::Disconnect => unsafe {
                let _ = DestroyWindow(self.hwnd);
                return;
            },
            Cmd::Refresh => {
                if let Some(i) = self.input() {
                    i.request_keyframe();
                }
            }
            Cmd::Combo(k) => {
                let host_os = conn_info.map_or(crate::proto::OS_MAC, |(os, _)| os);
                if let Some(combo) = session_ui::combos(host_os).get(k) {
                    if let Some(i) = self.input() {
                        i.combo(combo.scancodes);
                    }
                }
            }
            _ => {}
        }
        if reconnect {
            self.reconnect();
        }
        self.refresh_cursor();
        self.update_title();
        self.update_bar();
    }

    // ---- keyboard ---------------------------------------------------------------

    fn hotkey(&self, sc: u16) {
        match scancode_hotkey(sc) {
            Some(Action::Cmd(cmd)) => self.run_cmd(cmd),
            Some(Action::OpenMenu) => self.open_menu(),
            None => {}
        }
    }

    /// Ctrl+Alt+Shift physically held right now, from `HOOK_MODS` (see there).
    fn hotkey_mods_down() -> bool {
        let m = HOOK_MODS.load(Relaxed);
        m & 0b000011 != 0 && m & 0b001100 != 0 && m & 0b110000 != 0
    }

    /// Re-reads the modifiers from the system when the window gets focus. Keys pressed while it was
    /// in the background were not swallowed, so the system's view is exact at that moment.
    fn resync_mods() {
        let down = |vk: VIRTUAL_KEY| unsafe { GetAsyncKeyState(vk.0 as i32) } as u16 & 0x8000 != 0;
        let mut m = 0u8;
        for (i, vk) in [VK_LCONTROL, VK_RCONTROL, VK_LMENU, VK_RMENU, VK_LSHIFT, VK_RSHIFT].into_iter().enumerate() {
            if down(vk) {
                m |= 1 << i;
            }
        }
        HOOK_MODS.store(m, Relaxed);
    }

    /// Returns true when the key was consumed (forwarded or used as hotkey).
    fn on_key(&self, k: &KBDLLHOOKSTRUCT) -> bool {
        let up = k.flags.0 & LLKHF_UP.0 != 0;
        let ext = k.flags.0 & LLKHF_EXTENDED.0 != 0;
        if k.scanCode & 0x200 != 0 {
            return true; // synthetic LCtrl that AltGr sends on some layouts
        }
        let mut sc = (k.scanCode & 0xFF) as u16;
        if k.vkCode == VK_NUMLOCK.0 as u32 {
            sc = 0x45;
        } else if k.vkCode == VK_PAUSE.0 as u32 {
            return false;
        } else {
            if sc == 0 {
                sc = unsafe { MapVirtualKeyW(k.vkCode, MAPVK_VK_TO_VSC_EX) } as u16;
                if sc == 0 {
                    return false;
                }
            }
            if ext {
                sc |= 0xE000;
            }
        }

        let bit = match sc {
            SC_LCTRL | SC_RCTRL => 1,
            SC_LALT | SC_RALT => 2,
            SC_LSHIFT | SC_RSHIFT => 4,
            _ => 0,
        };
        if bit != 0 {
            let m = self.mods.get();
            self.mods.set(if up { m & !bit } else { m | bit });
        }

        if up {
            let mut sw = self.swallowed.borrow_mut();
            if let Some(i) = sw.iter().position(|s| *s == sc) {
                sw.swap_remove(i);
                return true;
            }
        } else if scancode_hotkey(sc).is_some() && Self::hotkey_mods_down() {
            self.swallowed.borrow_mut().push(sc);
            post(self.hwnd.0 as isize, WM_APP_HOTKEY, sc as usize);
            return true;
        }
        if (sc == 0x12 || sc == 0x32) && KEY_DIAG.fetch_add(1, Relaxed) < 40 {
            super::log_crumb(&format!(
                "key diag: sc=0x{sc:02x} vk=0x{:02x} up={up} flags=0x{:x} tracked_mods={} input={}",
                k.vkCode,
                k.flags.0,
                self.mods.get(),
                self.input().is_some()
            ));
        }
        if let Some(i) = self.input() {
            i.key(sc, !up);
        }
        true
    }
}

/// Physical modifier state for local hotkeys, one bit per key: LCtrl RCtrl LAlt RAlt LShift RShift.
/// Tracked from every hook event, also while the window is in the background or a menu is open, so
/// no release is missed. (GetAsyncKeyState can't be used: keys the hook swallows never reach it.)
static HOOK_MODS: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

fn track_mods(k: &KBDLLHOOKSTRUCT) {
    if k.scanCode & 0x200 != 0 {
        return; // synthetic LCtrl from AltGr
    }
    let bit = match VIRTUAL_KEY(k.vkCode as u16) {
        VK_LCONTROL => 1,
        VK_RCONTROL => 2,
        VK_LMENU => 4,
        VK_RMENU => 8,
        VK_LSHIFT => 16,
        VK_RSHIFT => 32,
        _ => return,
    };
    if k.flags.0 & LLKHF_UP.0 != 0 {
        HOOK_MODS.fetch_and(!bit, Relaxed);
    } else {
        HOOK_MODS.fetch_or(bit, Relaxed);
    }
}

/// Logged E / M key events (diagnostics for keys reported as not reaching the Mac).
static KEY_DIAG: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

unsafe extern "system" fn kb_hook(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let _cb = CbGuard::enter(3, HWND::default(), code as u32, wparam.0, lparam.0 as usize);
    if code == HC_ACTION as i32 {
        track_mods(&*(lparam.0 as *const KBDLLHOOKSTRUCT));
        if let Some(ui) = ui() {
            if !ui.menu_open.get() && GetForegroundWindow() == ui.hwnd && !IsIconic(ui.hwnd).as_bool() {
                let k = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
                if ui.on_key(k) {
                    return LRESULT(1);
                }
            }
        }
    }
    CallNextHookEx(None, code, wparam, lparam)
}

unsafe extern "system" fn bar_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let _cb = CbGuard::enter(2, hwnd, msg, wparam.0, lparam.0 as usize);
    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            match ui() {
                Some(ui) => ui.paint_toast(hwnd),
                None => {
                    let mut ps = PAINTSTRUCT::default();
                    BeginPaint(hwnd, &mut ps);
                    let _ = EndPaint(hwnd, &ps);
                }
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

unsafe extern "system" fn edge_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let _cb = CbGuard::enter(5, hwnd, msg, wparam.0, lparam.0 as usize);
    let Some(ui) = ui().filter(|u| u.edge == hwnd) else {
        if msg == WM_PAINT {
            let mut ps = PAINTSTRUCT::default();
            BeginPaint(hwnd, &mut ps);
            let _ = EndPaint(hwnd, &ps);
            return LRESULT(0);
        }
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    };
    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            ui.paint_edge();
            LRESULT(0)
        }
        WM_SETCURSOR => {
            SetCursor(ui.arrow);
            LRESULT(1)
        }
        WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONUP | WM_MOUSELEAVE | WM_TIMER => {
            ui.edge_mouse(msg, lo(lparam), hi(lparam));
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

/// The video child: swap chain target and everything the mouse does to the Mac.
unsafe extern "system" fn video_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let _cb = CbGuard::enter(4, hwnd, msg, wparam.0, lparam.0 as usize);
    let Some(ui) = ui().filter(|u| u.video_wnd == hwnd) else {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    };
    match msg {
        WM_SIZE => {
            ui.shared.set_size(lo(lparam) as u16 as u32, hi(lparam) as u16 as u32);
            ui.refresh_cursor();
            if wparam.0 as u32 != SIZE_MINIMIZED {
                // Report the new video area once the drag settles; the host re-sizes the stream to it.
                SetTimer(ui.hwnd, 3, 400, None);
            }
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_MOUSEMOVE => {
            if !ui.game.get() {
                const MK_LBUTTON: usize = 0x0001;
                if ui.buttons.get() & 1 != 0 && (wparam.0 & MK_LBUTTON) == 0 {
                    // Self-heal a missed WM_LBUTTONUP so the Mac never gets stuck dragging.
                    ui.button(0, false, lparam);
                }
                if let Some(i) = ui.input() {
                    let (x, y) = ui.map(lo(lparam), hi(lparam));
                    if ui.last_mouse.get() != Some((x, y)) {
                        ui.last_mouse.set(Some((x, y)));
                        i.mouse_move(x, y);
                    }
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN | WM_LBUTTONUP => {
            ui.button(0, msg == WM_LBUTTONDOWN, lparam);
            LRESULT(0)
        }
        WM_RBUTTONDOWN | WM_RBUTTONUP => {
            ui.button(1, msg == WM_RBUTTONDOWN, lparam);
            LRESULT(0)
        }
        WM_MBUTTONDOWN | WM_MBUTTONUP => {
            ui.button(2, msg == WM_MBUTTONDOWN, lparam);
            LRESULT(0)
        }
        WM_XBUTTONDOWN | WM_XBUTTONUP => {
            let b = if (wparam.0 >> 16) & 0xFFFF == 1 { 3 } else { 4 };
            ui.button(b, msg == WM_XBUTTONDOWN, lparam);
            LRESULT(1)
        }
        WM_CAPTURECHANGED => {
            if ui.buttons.get() != 0 && HWND(lparam.0 as *mut _) != hwnd {
                // Capture stolen (e.g. a system dialog): lift buttons at current Mac pointer pos.
                if let Some(i) = ui.input() {
                    for b in 0..5u8 {
                        if ui.buttons.get() & (1 << b) != 0 {
                            i.mouse_button_here(b, false);
                        }
                    }
                }
                ui.buttons.set(0);
            }
            LRESULT(0)
        }
        WM_SETCURSOR => {
            if (lparam.0 & 0xFFFF) as u32 == HTCLIENT {
                SetCursor(ui.current_cursor());
                LRESULT(1)
            } else {
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn track_leave(hwnd: HWND, nonclient: bool) {
    let mut tme = TRACKMOUSEEVENT {
        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
        dwFlags: if nonclient { TME_LEAVE | TME_NONCLIENT } else { TME_LEAVE },
        hwndTrack: hwnd,
        dwHoverTime: 0,
    };
    unsafe {
        let _ = TrackMouseEvent(&mut tme);
    }
}

fn caption_btn(ht: u32) -> Option<Btn> {
    match ht {
        HTMINBUTTON => Some(Btn::CapMin),
        HTMAXBUTTON => Some(Btn::CapMax),
        HTCLOSE => Some(Btn::CapClose),
        _ => None,
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let _cb = CbGuard::enter(1, hwnd, msg, wparam.0, lparam.0 as usize);
    let Some(ui) = ui() else {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    };
    if hwnd != ui.hwnd {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    match msg {
        // Drop the system caption (keep the side / bottom resize frame); our title bar is client area.
        WM_NCCALCSIZE if wparam.0 != 0 && !ui.fullscreen() => {
            let p = lparam.0 as *mut NCCALCSIZE_PARAMS;
            let top = (*p).rgrc[0].top;
            let r = DefWindowProcW(hwnd, msg, wparam, lparam);
            // Maximized windows hang over the screen edge by the frame thickness.
            (*p).rgrc[0].top = top + if IsZoomed(hwnd).as_bool() { ui.frame_thickness() } else { 0 };
            r
        }
        WM_NCHITTEST if !ui.fullscreen() => {
            let def = DefWindowProcW(hwnd, msg, wparam, lparam);
            if def.0 as u32 != HTCLIENT {
                return def;
            }
            let mut p = POINT { x: lo(lparam), y: hi(lparam) };
            let _ = ScreenToClient(hwnd, &mut p);
            let f = ui.frame_thickness();
            if !IsZoomed(hwnd).as_bool() && p.y < f {
                let (w, _) = ui.client_size();
                let ht = if p.x < f * 2 {
                    HTTOPLEFT
                } else if p.x >= w as i32 - f * 2 {
                    HTTOPRIGHT
                } else {
                    HTTOP
                };
                return LRESULT(ht as isize);
            }
            if p.y < ui.title_h() {
                let ht = match ui.title_hit(p.x, p.y) {
                    Some(Btn::CapMin) => HTMINBUTTON,
                    Some(Btn::CapMax) => HTMAXBUTTON, // Windows 11 shows snap layouts on hover
                    Some(Btn::CapClose) => HTCLOSE,
                    Some(_) => HTCLIENT,
                    None => HTCAPTION,
                };
                return LRESULT(ht as isize);
            }
            def
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            ui.paint_title();
            LRESULT(0)
        }
        WM_ACTIVATE => {
            ui.active.set((wparam.0 & 0xFFFF) as u32 != WA_INACTIVE);
            ui.invalidate_title();
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_SIZE => {
            let minimized = wparam.0 as u32 == SIZE_MINIMIZED;
            if ui.minimized.get() != minimized {
                ui.minimized.set(minimized);
                if let Some(i) = ui.input() {
                    i.set_visible(!minimized);
                }
            }
            if !minimized {
                ui.layout();
                ui.clip();
                ui.update_bar();
            }
            LRESULT(0)
        }
        WM_MOVE => {
            ui.clip();
            ui.update_bar();
            LRESULT(0)
        }
        // Mouse over our title bar (its client part: the toolbar buttons).
        WM_MOUSEMOVE => {
            track_leave(hwnd, false);
            ui.set_title_hover(ui.title_hit(lo(lparam), hi(lparam)));
            LRESULT(0)
        }
        WM_NCMOUSEMOVE => {
            track_leave(hwnd, true);
            ui.set_title_hover(caption_btn(wparam.0 as u32));
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_MOUSELEAVE | WM_NCMOUSELEAVE => {
            ui.refresh_title_hover();
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let hit = ui.title_hit(lo(lparam), hi(lparam));
            ui.title_press.set(hit);
            if hit.is_some() {
                SetCapture(hwnd);
            }
            ui.invalidate_title();
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            if GetCapture() == hwnd {
                let _ = ReleaseCapture();
            }
            let pressed = ui.title_press.take();
            ui.invalidate_title();
            let hit = ui.title_hit(lo(lparam), hi(lparam));
            if let Some(b) = pressed.filter(|p| Some(*p) == hit) {
                let anchor = ui.title_button_rect(b);
                ui.act(b, anchor);
            }
            LRESULT(0)
        }
        // Caption buttons: handled here so DefWindowProc never draws classic ones.
        WM_NCLBUTTONDOWN | WM_NCLBUTTONDBLCLK if caption_btn(wparam.0 as u32).is_some() => {
            ui.title_press.set(caption_btn(wparam.0 as u32));
            ui.invalidate_title();
            LRESULT(0)
        }
        WM_NCLBUTTONUP if caption_btn(wparam.0 as u32).is_some() => {
            let b = caption_btn(wparam.0 as u32).unwrap();
            let pressed = ui.title_press.take();
            ui.invalidate_title();
            if pressed == Some(b) {
                ui.act(b, RECT::default());
            }
            LRESULT(0)
        }
        WM_INPUT => {
            ui.on_raw_input(lparam);
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        // The wheel goes to the focus window (this one): forward it when over the video.
        WM_MOUSEWHEEL => {
            if ui.cursor_inside() {
                if let Some(i) = ui.input() {
                    i.scroll(0, ((wparam.0 >> 16) & 0xFFFF) as u16 as i16);
                }
            }
            LRESULT(0)
        }
        WM_MOUSEHWHEEL => {
            if ui.cursor_inside() {
                if let Some(i) = ui.input() {
                    i.scroll(((wparam.0 >> 16) & 0xFFFF) as u16 as i16, 0);
                }
            }
            LRESULT(0)
        }
        WM_SETCURSOR => {
            if (lparam.0 & 0xFFFF) as u32 == HTCLIENT && HWND(wparam.0 as *mut _) == hwnd {
                SetCursor(ui.arrow);
                LRESULT(1)
            } else {
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
        }
        WM_SETFOCUS => {
            Ui::resync_mods();
            ui.clip();
            LRESULT(0)
        }
        WM_KILLFOCUS => {
            ui.focus_lost();
            LRESULT(0)
        }
        WM_ACTIVATEAPP => {
            if wparam.0 == 0 {
                ui.focus_lost();
            }
            LRESULT(0)
        }
        WM_SYSCOMMAND if (wparam.0 & 0xFFF0) as u32 == SC_KEYMENU => LRESULT(0),
        WM_CLIPBOARDUPDATE => {
            ui.on_clipboard_update();
            LRESULT(0)
        }
        WM_TIMER => {
            if wparam.0 == 3 {
                let _ = KillTimer(hwnd, 3);
                ui.send_viewport();
            } else if wparam.0 == 1 {
                ui.tick_stats();
                ui.update_title();
                ui.update_bar();
            } else {
                if ui.ctl.stop.load(Relaxed) {
                    let _ = DestroyWindow(hwnd);
                    return LRESULT(0);
                }
                let expired = ui.notice.borrow().as_ref().is_some_and(|(_, t)| t.elapsed() > Duration::from_secs(4));
                if expired && !ui.pending.get() {
                    ui.clear_notice();
                }
            }
            LRESULT(0)
        }
        // The system switched light / dark (the title bar may follow it).
        WM_SETTINGCHANGE => {
            chrome::system_theme_changed();
            ui.invalidate_title();
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
        WM_DPICHANGED => {
            let r = &*(lparam.0 as *const RECT);
            let _ = SetWindowPos(hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
            let sc = ((wparam.0 & 0xFFFF) as f32 / 96.0).max(1.0);
            let old = ui.font.replace(make_font(sc));
            let _ = DeleteObject(old);
            let old = ui.glyph_font.replace(chrome::make_glyph_font(16.0 * sc));
            let _ = DeleteObject(old);
            let old = ui.cap_font.replace(chrome::make_glyph_font(10.0 * sc));
            let _ = DeleteObject(old);
            ui.bar_size.set((0, 0));
            ui.edge_shape.set((0, 0));
            ui.layout();
            ui.update_bar();
            LRESULT(0)
        }
        WM_APP_EVENTS => {
            ui.handle_events();
            LRESULT(0)
        }
        WM_APP_CONNECTED => {
            ui.on_connected();
            LRESULT(0)
        }
        WM_APP_HOTKEY => {
            ui.hotkey(wparam.0 as u16);
            LRESULT(0)
        }
        WM_APP_MENU => {
            ui.open_menu();
            LRESULT(0)
        }
        WM_APP_FATAL => {
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_APP_PING => {
            super::HB_UI.store(crate::net::now_us(), Relaxed);
            LRESULT(0)
        }
        WM_DESTROY => {
            ui.shared.quit.store(true, Relaxed);
            if ui.clip_listening.get() {
                clipboard::listen(hwnd, false);
            }
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}
