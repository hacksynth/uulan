//! Window chrome, drawn by us:
//! - window mode: a title bar that carries the toolbar and the min / max / close buttons, so
//!   nothing covers the video;
//! - fullscreen: a small tab on the top edge (draggable along it) that opens a toolbar panel;
//! - a click-through toast for short notices.

use super::*;

pub(super) const TITLE_H: f32 = 34.0;
const CAP_W: f32 = 46.0;
const TAB_W: f32 = 56.0;
/// Chevron at the right end of the stats tab (logical px).
const TAB_CHEVRON_W: f32 = 18.0;
const TAB_H: f32 = 12.0;
const PANEL_H: f32 = 40.0;

const fn rgb(r: u8, g: u8, b: u8) -> COLORREF {
    COLORREF(r as u32 | (g as u32) << 8 | (b as u32) << 16)
}
const CLOSE_HOVER: COLORREF = rgb(196, 43, 28);
const CLOSE_PRESS: COLORREF = rgb(150, 30, 20);
const WHITE: COLORREF = rgb(255, 255, 255);

/// Colors of the title bar (light or dark, after the app's appearance) and of the fullscreen
/// edge tab / panel (always dark: it sits on the video).
#[derive(Clone, Copy, PartialEq)]
pub(super) struct Pal {
    bg: COLORREF,
    hover: COLORREF,
    press: COLORREF,
    /// A toggle that is on.
    active: COLORREF,
    text: COLORREF,
    dim: COLORREF,
    accent: COLORREF,
    /// The current display's tab.
    tab: COLORREF,
    tab_border: COLORREF,
}

const DARK: Pal = Pal {
    bg: rgb(32, 32, 32),
    hover: rgb(55, 55, 55),
    press: rgb(68, 68, 68),
    active: rgb(38, 56, 74),
    text: rgb(235, 235, 235),
    dim: rgb(150, 150, 150),
    accent: rgb(96, 205, 255),
    tab: rgb(58, 58, 58),
    tab_border: rgb(74, 74, 74),
};

const LIGHT: Pal = Pal {
    bg: rgb(243, 243, 243),
    hover: rgb(228, 228, 228),
    press: rgb(214, 214, 214),
    active: rgb(218, 232, 248),
    text: rgb(27, 27, 27),
    dim: rgb(105, 105, 105),
    accent: rgb(0, 95, 184),
    tab: rgb(255, 255, 255),
    tab_border: rgb(208, 208, 208),
};

/// 0: not read yet, 1: light, 2: dark.
static SYSTEM_LIGHT: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

/// The system's light / dark setting changed (WM_SETTINGCHANGE "ImmersiveColorSet").
pub(super) fn system_theme_changed() {
    SYSTEM_LIGHT.store(0, Relaxed);
}

fn system_light() -> bool {
    match SYSTEM_LIGHT.load(Relaxed) {
        1 => true,
        2 => false,
        _ => {
            use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
            let mut v: u32 = 0;
            let mut n = 4u32;
            let r = unsafe {
                RegGetValueW(
                    HKEY_CURRENT_USER,
                    w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
                    w!("AppsUseLightTheme"),
                    RRF_RT_REG_DWORD,
                    None,
                    Some(&mut v as *mut u32 as *mut core::ffi::c_void),
                    Some(&mut n),
                )
            };
            // No value (older Windows): light, Windows' default.
            let light = r.is_err() || v != 0;
            SYSTEM_LIGHT.store(if light { 1 } else { 2 }, Relaxed);
            light
        }
    }
}

/// The title bar follows the app's appearance (设置 › 外观), by default the system's.
pub(super) fn title_light() -> bool {
    match uulan_core::config::Appearance::current() {
        uulan_core::config::Appearance::Light => true,
        uulan_core::config::Appearance::Dark => false,
        uulan_core::config::Appearance::System => system_light(),
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Btn {
    Tool(Tool),
    /// Display tab: index into the host's display list.
    Display(usize),
    Collapse,
    CapMin,
    CapMax,
    CapClose,
}

impl Btn {
    fn caption(self) -> bool {
        matches!(self, Btn::CapMin | Btn::CapMax | Btn::CapClose)
    }
}

#[derive(Clone, Copy)]
pub(super) struct Item {
    pub btn: Btn,
    glyph: u16,
    label: &'static str,
    active: bool,
}

/// A laid-out button: item, rectangle (client coordinates of its window), label shown.
pub(super) type Placed = (Item, RECT, bool);

/// A laid-out display tab.
pub(super) struct TabPlaced {
    k: usize,
    text: String,
    rc: RECT,
    current: bool,
}

/// The fullscreen panel, left to right: display tabs, stats text, buttons; and its width.
struct PanelLayout {
    tabs: Vec<TabPlaced>,
    stats: Option<RECT>,
    items: Vec<Placed>,
    width: i32,
}

/// Icon font: Segoe Fluent Icons (Windows 11), else Segoe MDL2 Assets (same code points).
pub(super) fn make_glyph_font(px: f32) -> HFONT {
    unsafe {
        for face in ["Segoe Fluent Icons", "Segoe MDL2 Assets"] {
            let f = CreateFontW(
                -(px.round() as i32),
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
                (DEFAULT_PITCH.0 | FF_DONTCARE.0) as u32,
                &HSTRING::from(face),
            );
            let hdc = GetDC(None);
            let old = SelectObject(hdc, f);
            let mut name = [0u16; 64];
            let n = GetTextFaceW(hdc, Some(&mut name)).max(0) as usize;
            SelectObject(hdc, old);
            ReleaseDC(None, hdc);
            let got: String = String::from_utf16_lossy(&name[..n.min(64)]).trim_end_matches('\0').to_string();
            if got.eq_ignore_ascii_case(face) || face == "Segoe MDL2 Assets" {
                return f;
            }
            let _ = DeleteObject(f);
        }
        HFONT::default()
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

unsafe fn fill(hdc: HDC, rc: &RECT, c: COLORREF) {
    let b = CreateSolidBrush(c);
    FillRect(hdc, rc, b);
    let _ = DeleteObject(b);
}

unsafe fn round_fill(hdc: HDC, rc: &RECT, r: i32, c: COLORREF) {
    let b = CreateSolidBrush(c);
    let ob = SelectObject(hdc, b);
    let op = SelectObject(hdc, GetStockObject(NULL_PEN));
    let _ = RoundRect(hdc, rc.left, rc.top, rc.right + 1, rc.bottom + 1, r, r);
    SelectObject(hdc, op);
    SelectObject(hdc, ob);
    let _ = DeleteObject(b);
}

unsafe fn round_frame(hdc: HDC, rc: &RECT, r: i32, fill_c: COLORREF, border: COLORREF) {
    let b = CreateSolidBrush(fill_c);
    let pen = CreatePen(PS_SOLID, 1, border);
    let ob = SelectObject(hdc, b);
    let op = SelectObject(hdc, pen);
    let _ = RoundRect(hdc, rc.left, rc.top, rc.right, rc.bottom, r, r);
    SelectObject(hdc, op);
    SelectObject(hdc, ob);
    let _ = DeleteObject(pen);
    let _ = DeleteObject(b);
}

unsafe fn text(hdc: HDC, s: &str, rc: &RECT, color: COLORREF, flags: DRAW_TEXT_FORMAT) {
    // An empty Vec's pointer is dangling (0x2) and DrawTextW reads it even for length 0.
    if s.is_empty() {
        return;
    }
    let mut w = wide(s);
    let mut r = *rc;
    SetTextColor(hdc, color);
    DrawTextW(hdc, &mut w, &mut r, flags | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX);
}

fn inside(rc: &RECT, x: i32, y: i32) -> bool {
    x >= rc.left && x < rc.right && y >= rc.top && y < rc.bottom
}

/// Double-buffered paint of a whole window.
unsafe fn paint_buffered(hwnd: HWND, height: Option<i32>, f: impl FnOnce(HDC, RECT)) {
    let mut ps = PAINTSTRUCT::default();
    let hdc = BeginPaint(hwnd, &mut ps);
    let mut rc = RECT::default();
    let _ = GetClientRect(hwnd, &mut rc);
    if let Some(h) = height {
        rc.bottom = rc.top + h;
    }
    let (w, h) = (rc.right - rc.left, rc.bottom - rc.top);
    if w > 0 && h > 0 {
        let mem = CreateCompatibleDC(hdc);
        let bmp = CreateCompatibleBitmap(hdc, w, h);
        let old = SelectObject(mem, bmp);
        SetBkMode(mem, TRANSPARENT);
        f(mem, rc);
        let _ = BitBlt(hdc, 0, 0, w, h, mem, 0, 0, SRCCOPY);
        SelectObject(mem, old);
        let _ = DeleteObject(bmp);
        let _ = DeleteDC(mem);
    }
    let _ = EndPaint(hwnd, &ps);
}

impl Ui {
    // ---- geometry -----------------------------------------------------------------

    pub(super) fn title_h(&self) -> i32 {
        if self.fullscreen() {
            0
        } else {
            (TITLE_H * self.scale()).round() as i32
        }
    }

    fn main_client(&self) -> (i32, i32) {
        let mut rc = RECT::default();
        unsafe {
            let _ = GetClientRect(self.hwnd, &mut rc);
        }
        (rc.right - rc.left, rc.bottom - rc.top)
    }

    /// Resize border inside the client area at the top (the caption was removed there).
    pub(super) fn frame_thickness(&self) -> i32 {
        unsafe {
            let dpi = GetDpiForWindow(self.hwnd).max(96);
            GetSystemMetricsForDpi(SM_CYFRAME, dpi) + GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi)
        }
    }

    /// Video child below the title bar (whole window in fullscreen).
    pub(super) fn layout(&self) {
        let (w, h) = self.main_client();
        let t = self.title_h().min(h.max(0));
        unsafe {
            let _ = SetWindowPos(self.video_wnd, None, 0, t, w.max(1), (h - t).max(1), SWP_NOZORDER | SWP_NOACTIVATE);
        }
        self.invalidate_title();
    }

    pub(super) fn invalidate_title(&self) {
        let t = self.title_h();
        if t > 0 {
            let (w, _) = self.main_client();
            unsafe {
                let _ = InvalidateRect(self.hwnd, Some(&RECT { left: 0, top: 0, right: w, bottom: t }), false);
            }
        }
    }

    fn text_width(&self, s: &str) -> i32 {
        if s.is_empty() {
            return 0;
        }
        unsafe {
            let hdc = GetDC(self.hwnd);
            let old = SelectObject(hdc, self.font.get());
            let mut sz = SIZE::default();
            let _ = GetTextExtentPoint32W(hdc, &wide(s), &mut sz);
            SelectObject(hdc, old);
            ReleaseDC(self.hwnd, hdc);
            sz.cx
        }
    }

    fn tool_items(&self, panel: bool) -> Vec<Item> {
        self.with_ui_state(|st| {
            session_ui::toolbar(st, panel)
                .into_iter()
                .map(|t| {
                    let glyph = match t.tool {
                        Tool::Quality => 0xE7F4,
                        Tool::Keys => 0xE765,
                        Tool::Game => 0xE7FC,
                        Tool::Audio => if t.active { 0xE767 } else { 0xE74F },
                        Tool::Stats => 0xE9D9,
                        Tool::Fullscreen => if t.active { 0xE73F } else { 0xE740 },
                        Tool::Minimize => 0xE921,
                        Tool::Disconnect => 0xE7E8,
                        Tool::More => 0xE712,
                    };
                    let active = matches!(t.tool, Tool::Game | Tool::Stats) && t.active;
                    Item { btn: Btn::Tool(t.tool), glyph, label: t.label, active }
                })
                .collect()
        })
    }

    fn btn_width(&self, it: &Item, label: bool) -> i32 {
        let s = self.scale();
        if !label || it.label.is_empty() {
            (36.0 * s) as i32
        } else {
            (36.0 * s) as i32 + self.text_width(it.label) + (8.0 * s) as i32
        }
    }

    /// Title bar: (buttons right to left, text area).
    pub(super) fn title_layout(&self) -> (Vec<Placed>, RECT) {
        let s = self.scale();
        let (w, _) = self.main_client();
        let th = self.title_h();
        let mut out = Vec::new();
        let mut x = w;
        let maxed = unsafe { IsZoomed(self.hwnd).as_bool() };
        for (btn, glyph) in [(Btn::CapClose, 0xE8BB), (Btn::CapMax, if maxed { 0xE923 } else { 0xE922 }), (Btn::CapMin, 0xE921)] {
            let bw = (CAP_W * s) as i32;
            out.push((Item { btn, glyph, label: "", active: false }, RECT { left: x - bw, top: 0, right: x, bottom: th }, false));
            x -= bw;
        }
        x -= (8.0 * s) as i32;
        let items = self.tool_items(false);
        let gap = (2.0 * s) as i32;
        let with_labels: i32 = items.iter().map(|i| self.btn_width(i, true) + gap).sum();
        let labels = x - with_labels >= (220.0 * s) as i32;
        let pad = (4.0 * s) as i32;
        for it in items.iter().rev() {
            let bw = self.btn_width(it, labels);
            out.push((*it, RECT { left: x - bw, top: pad, right: x, bottom: th - pad }, labels));
            x -= bw + gap;
        }
        let text = RECT { left: (14.0 * s) as i32, top: 0, right: x - (8.0 * s) as i32, bottom: th };
        (out, text)
    }

    pub(super) fn title_hit(&self, x: i32, y: i32) -> Option<Btn> {
        if y < 0 || y >= self.title_h() {
            return None;
        }
        let (items, text) = self.title_layout();
        if let Some((i, _, _)) = items.into_iter().find(|(_, rc, _)| inside(rc, x, y)) {
            return Some(i.btn);
        }
        self.title_tabs(&text).0.into_iter().find(|t| inside(&t.rc, x, y)).map(|t| Btn::Display(t.k))
    }

    /// Display tabs after the host name in the title bar's text area, and where the status
    /// text starts. Full labels if they fit, else "显示屏 N", else as many as fit.
    fn title_tabs(&self, text: &RECT) -> (Vec<TabPlaced>, i32) {
        let s = self.scale();
        let host_w = self.text_width(&self.host_name());
        let tabs = self.with_ui_state(session_ui::display_tabs);
        let mut x = text.left + host_w + (12.0 * s) as i32;
        if tabs.is_empty() {
            return (Vec::new(), text.left + host_w + (14.0 * s) as i32);
        }
        let pad = (10.0 * s) as i32;
        let gap = (4.0 * s) as i32;
        let room = text.right - x - (60.0 * s) as i32;
        let full: i32 = tabs.iter().map(|t| self.text_width(&t.label) + 2 * pad + gap).sum();
        let short = full > room;
        let (top, bottom) = ((6.0 * s) as i32, self.title_h() - (6.0 * s) as i32);
        let mut out = Vec::new();
        for (k, t) in tabs.into_iter().enumerate() {
            let label = if short { t.short } else { t.label };
            let w = self.text_width(&label) + 2 * pad;
            if x + w > text.right {
                break;
            }
            out.push(TabPlaced { k, text: label, rc: RECT { left: x, top, right: x + w, bottom }, current: t.current });
            x += w + gap;
        }
        (out, x + (10.0 * s) as i32)
    }

    unsafe fn draw_tab(&self, hdc: HDC, t: &TabPlaced, hover: bool, press: bool, pal: &Pal) {
        let r = (7.0 * self.scale()) as i32;
        if t.current {
            round_frame(hdc, &t.rc, r, pal.tab, pal.tab_border);
        } else if press {
            round_fill(hdc, &t.rc, r, pal.press);
        } else if hover {
            round_fill(hdc, &t.rc, r, pal.hover);
        }
        let color = if t.current || hover { pal.text } else { pal.dim };
        text(hdc, &t.text, &t.rc, color, DT_CENTER);
    }

    pub(super) fn title_pal(&self) -> &'static Pal {
        if title_light() {
            &LIGHT
        } else {
            &DARK
        }
    }

    fn title_status(&self) -> String {
        let mut t = String::new();
        if self.game.get() {
            t += "游戏模式  ·  ";
        }
        if self.req.borrow().settings.show_stats {
            t += &self.stats_short.borrow();
        }
        t
    }

    // ---- drawing ------------------------------------------------------------------

    unsafe fn draw_button(&self, hdc: HDC, p: &Placed, hover: bool, press: bool, pal: &Pal) {
        let (it, rc, label) = p;
        let s = self.scale();
        if it.btn.caption() {
            let close = it.btn == Btn::CapClose;
            let c = match (close, hover, press) {
                (true, _, true) => Some(CLOSE_PRESS),
                (true, true, _) => Some(CLOSE_HOVER),
                (false, _, true) => Some(pal.press),
                (false, true, _) => Some(pal.hover),
                _ => None,
            };
            if let Some(c) = c {
                fill(hdc, rc, c);
            }
            let old = SelectObject(hdc, self.cap_font.get());
            let color = if close && (hover || press) {
                WHITE
            } else if self.active.get() || hover {
                pal.text
            } else {
                pal.dim
            };
            text(hdc, &String::from_utf16_lossy(&[it.glyph]), rc, color, DT_CENTER);
            SelectObject(hdc, old);
            return;
        }
        let back = if press {
            Some(pal.press)
        } else if hover {
            Some(pal.hover)
        } else if it.active {
            Some(pal.active)
        } else {
            None
        };
        if let Some(c) = back {
            round_fill(hdc, rc, (8.0 * s) as i32, c);
        }
        let color = if it.active { pal.accent } else { pal.text };
        let icon = if *label && !it.label.is_empty() {
            RECT { left: rc.left + (10.0 * s) as i32, top: rc.top, right: rc.left + (30.0 * s) as i32, bottom: rc.bottom }
        } else {
            *rc
        };
        let old = SelectObject(hdc, self.glyph_font.get());
        text(hdc, &String::from_utf16_lossy(&[it.glyph]), &icon, color, DT_CENTER);
        SelectObject(hdc, self.font.get());
        if *label && !it.label.is_empty() {
            let lr = RECT { left: icon.right + (4.0 * s) as i32, top: rc.top, right: rc.right, bottom: rc.bottom };
            text(hdc, it.label, &lr, color, DT_LEFT);
        }
        SelectObject(hdc, old);
    }

    /// WM_PAINT of the main window: only the title bar is ours, the rest is the video child.
    pub(super) fn paint_title(&self) {
        let th = self.title_h();
        unsafe {
            if th == 0 {
                let mut ps = PAINTSTRUCT::default();
                BeginPaint(self.hwnd, &mut ps);
                let _ = EndPaint(self.hwnd, &ps);
                return;
            }
            let pal = self.title_pal();
            self.sync_frame_theme(pal);
            paint_buffered(self.hwnd, Some(th), |hdc, rc| {
                fill(hdc, &rc, pal.bg);
                let (items, trc) = self.title_layout();
                let hover = self.title_hover.get();
                let press = self.title_press.get();
                for p in &items {
                    self.draw_button(hdc, p, hover == Some(p.0.btn), press == Some(p.0.btn), pal);
                }
                let old = SelectObject(hdc, self.font.get());
                let host = self.host_name();
                let main_color = if self.active.get() { pal.text } else { pal.dim };
                text(hdc, &host, &trc, main_color, DT_LEFT | DT_END_ELLIPSIS);
                let (tabs, status_left) = self.title_tabs(&trc);
                for t in &tabs {
                    let b = Some(Btn::Display(t.k));
                    self.draw_tab(hdc, t, hover == b, press == b, pal);
                }
                let status = self.title_status();
                if !status.is_empty() {
                    let s = self.scale();
                    let r2 = RECT { left: status_left, ..trc };
                    if r2.right - r2.left > (40.0 * s) as i32 {
                        text(hdc, &status, &r2, pal.dim, DT_LEFT | DT_END_ELLIPSIS);
                    }
                }
                SelectObject(hdc, old);
            });
        }
    }

    /// The window frame (DWM: the thin border, the resize edges) in the title bar's mode.
    fn sync_frame_theme(&self, pal: &Pal) {
        let dark = *pal == DARK;
        if self.frame_dark.get() != Some(dark) {
            self.frame_dark.set(Some(dark));
            use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE};
            let v = BOOL::from(dark);
            unsafe {
                let _ = DwmSetWindowAttribute(
                    self.hwnd,
                    DWMWA_USE_IMMERSIVE_DARK_MODE,
                    &v as *const BOOL as *const core::ffi::c_void,
                    std::mem::size_of::<BOOL>() as u32,
                );
            }
        }
    }

    // ---- title bar mouse ------------------------------------------------------------

    pub(super) fn set_title_hover(&self, b: Option<Btn>) {
        if self.title_hover.get() != b {
            self.title_hover.set(b);
            self.invalidate_title();
        }
    }

    /// Hover from the current cursor position (after enter / leave in either client or NC area).
    pub(super) fn refresh_title_hover(&self) {
        let mut p = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut p);
            let _ = ScreenToClient(self.hwnd, &mut p);
        }
        let h = self.title_hit(p.x, p.y);
        self.set_title_hover(h);
        if h.is_none() {
            self.title_press.set(None);
        }
    }

    pub(super) fn title_button_rect(&self, b: Btn) -> RECT {
        let rc = self.title_layout().0.into_iter().find(|(i, _, _)| i.btn == b).map(|(_, r, _)| r).unwrap_or_default();
        let mut tl = POINT { x: rc.left, y: rc.top };
        let mut br = POINT { x: rc.right, y: rc.bottom };
        unsafe {
            let _ = ClientToScreen(self.hwnd, &mut tl);
            let _ = ClientToScreen(self.hwnd, &mut br);
        }
        RECT { left: tl.x, top: tl.y, right: br.x, bottom: br.y }
    }

    /// A toolbar / caption button was clicked; `anchor` is its screen rectangle.
    pub(super) fn act(&self, b: Btn, anchor: RECT) {
        let below = POINT { x: anchor.left, y: anchor.bottom + 2 };
        match b {
            Btn::Tool(t) => {
                if let Some(menu) = t.menu() {
                    self.popup_menu(menu, below);
                } else if let Some(cmd) = t.cmd() {
                    self.run_cmd(cmd);
                }
            }
            Btn::Display(k) => self.run_cmd(Cmd::Display(k)),
            Btn::CapMin => self.run_cmd(Cmd::Minimize),
            Btn::CapClose => self.run_cmd(Cmd::Disconnect),
            Btn::CapMax => unsafe {
                let zoomed = IsZoomed(self.hwnd).as_bool();
                let _ = ShowWindow(self.hwnd, if zoomed { SW_RESTORE } else { SW_MAXIMIZE });
            },
            Btn::Collapse => {
                self.edge_open.set(false);
                self.update_edge();
            }
        }
    }

    // ---- fullscreen edge tab / panel -------------------------------------------------

    fn monitor_rect(&self) -> RECT {
        unsafe {
            let mon = MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONEAREST);
            let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
            let _ = GetMonitorInfoW(mon, &mut mi);
            mi.rcMonitor
        }
    }

    fn panel_layout(&self) -> PanelLayout {
        let s = self.scale();
        let h = (PANEL_H * s) as i32;
        let pad = (5.0 * s) as i32;
        let gap = (2.0 * s) as i32;
        let mut x = (8.0 * s) as i32;
        let mut tabs = Vec::new();
        for (k, t) in self.with_ui_state(session_ui::display_tabs).into_iter().enumerate() {
            let w = self.text_width(&t.short) + (20.0 * s) as i32;
            tabs.push(TabPlaced { k, text: t.short, rc: RECT { left: x, top: (7.0 * s) as i32, right: x + w, bottom: h - (7.0 * s) as i32 }, current: t.current });
            x += w + (4.0 * s) as i32;
        }
        if !tabs.is_empty() {
            x += (8.0 * s) as i32;
        }
        let mut stats_rc = None;
        let status = self.title_status();
        if !status.is_empty() {
            let w = self.text_width(&status);
            stats_rc = Some(RECT { left: x + (4.0 * s) as i32, top: 0, right: x + (4.0 * s) as i32 + w, bottom: h });
            x += w + (16.0 * s) as i32;
        }
        let mut out = Vec::new();
        for it in self.tool_items(true) {
            let bw = self.btn_width(&it, true);
            out.push((it, RECT { left: x, top: pad, right: x + bw, bottom: h - pad }, true));
            x += bw + gap;
        }
        let it = Item { btn: Btn::Collapse, glyph: 0xE70E, label: "", active: false };
        let bw = (34.0 * s) as i32;
        out.push((it, RECT { left: x, top: pad, right: x + bw, bottom: h - pad }, false));
        x += bw + (6.0 * s) as i32;
        PanelLayout { tabs, stats: stats_rc, items: out, width: x }
    }

    fn edge_size(&self) -> (i32, i32) {
        let s = self.scale();
        if self.edge_open.get() {
            (self.panel_layout().width, (PANEL_H * s) as i32)
        } else if self.req.borrow().settings.show_stats && !self.stats_short.borrow().is_empty() {
            // Stats text plus the tab's chevron, so it still reads as the toolbar button.
            (self.text_width(&self.stats_short.borrow()) + ((28.0 + TAB_CHEVRON_W) * s) as i32, (24.0 * s) as i32)
        } else {
            ((TAB_W * s) as i32, (TAB_H * s) as i32)
        }
    }

    pub(super) fn update_edge(&self) {
        unsafe {
            let show = self.fullscreen()
                && self.req.borrow().settings.show_toolbar
                && !self.game.get()
                && IsWindowVisible(self.hwnd).as_bool()
                && !IsIconic(self.hwnd).as_bool();
            if !show {
                self.edge_open.set(false);
                let _ = ShowWindow(self.edge, SW_HIDE);
                return;
            }
            let mon = self.monitor_rect();
            let (w, h) = self.edge_size();
            let pos = self.req.borrow().settings.edge_pos.clamp(0.0, 1.0);
            let mw = mon.right - mon.left;
            let x = (mon.left + (pos * mw as f32) as i32 - w / 2).clamp(mon.left, (mon.right - w).max(mon.left));
            let _ = SetWindowPos(self.edge, None, x, mon.top, w, h, SWP_NOACTIVATE | SWP_NOZORDER | SWP_SHOWWINDOW);
            if self.edge_shape.get() != (w, h) {
                self.edge_shape.set((w, h));
                let r = (if self.edge_open.get() { 12.0 } else { 10.0 } * self.scale()) as i32;
                // Rounded at the bottom only: the tab hangs from the screen edge.
                let rgn = CreateRoundRectRgn(0, -r, w + 1, h + 1, r, r);
                SetWindowRgn(self.edge, rgn, true);
            }
            let _ = InvalidateRect(self.edge, None, false);
        }
    }

    pub(super) fn paint_edge(&self) {
        unsafe {
            paint_buffered(self.edge, None, |hdc, rc| {
                let pal = &DARK;
                let open = self.edge_open.get();
                let hover = self.edge_hover.get();
                fill(hdc, &rc, if !open && hover == Some(Btn::Tool(Tool::More)) { pal.hover } else { pal.bg });
                let old = SelectObject(hdc, self.font.get());
                if open {
                    let l = self.panel_layout();
                    let press = self.edge_press_btn.get();
                    for t in &l.tabs {
                        let b = Some(Btn::Display(t.k));
                        self.draw_tab(hdc, t, hover == b, press == b, pal);
                    }
                    if let Some(r) = l.stats {
                        text(hdc, &self.title_status(), &r, pal.dim, DT_LEFT);
                    }
                    for p in &l.items {
                        self.draw_button(hdc, p, hover == Some(p.0.btn), press == Some(p.0.btn), pal);
                    }
                } else if self.req.borrow().settings.show_stats && !self.stats_short.borrow().is_empty() {
                    let cw = (TAB_CHEVRON_W * self.scale()) as i32;
                    let pad = (6.0 * self.scale()) as i32;
                    let body = RECT { right: rc.right - cw, ..rc };
                    text(hdc, &self.stats_short.borrow(), &body, pal.text, DT_CENTER);
                    SelectObject(hdc, self.cap_font.get());
                    let chev = RECT { left: rc.right - cw - pad, right: rc.right - pad, ..rc };
                    text(hdc, &String::from_utf16_lossy(&[0xE70D]), &chev, pal.dim, DT_CENTER);
                } else {
                    SelectObject(hdc, self.cap_font.get());
                    text(hdc, &String::from_utf16_lossy(&[0xE70D]), &rc, pal.text, DT_CENTER);
                }
                SelectObject(hdc, old);
            });
        }
    }

    fn edge_hit(&self, x: i32, y: i32) -> Option<Btn> {
        if !self.edge_open.get() {
            return Some(Btn::Tool(Tool::More)); // the whole tab
        }
        let l = self.panel_layout();
        if let Some(t) = l.tabs.iter().find(|t| inside(&t.rc, x, y)) {
            return Some(Btn::Display(t.k));
        }
        l.items.into_iter().find(|(_, rc, _)| inside(rc, x, y)).map(|(i, _, _)| i.btn)
    }

    fn edge_screen_rect(&self, b: Btn) -> RECT {
        let mut rc = RECT::default();
        unsafe {
            let _ = GetWindowRect(self.edge, &mut rc);
        }
        if self.edge_open.get() {
            if let Some((_, r, _)) = self.panel_layout().items.into_iter().find(|(i, _, _)| i.btn == b) {
                return RECT { left: rc.left + r.left, top: rc.top + r.top, right: rc.left + r.right, bottom: rc.top + r.bottom };
            }
        }
        rc
    }

    pub(super) fn edge_mouse(&self, msg: u32, x: i32, y: i32) {
        unsafe {
            match msg {
                WM_MOUSEMOVE => {
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: self.edge,
                        dwHoverTime: 0,
                    };
                    let _ = TrackMouseEvent(&mut tme);
                    let _ = KillTimer(self.edge, 1);
                    if let Some((sx, wx, dragging)) = self.edge_drag.get() {
                        let mut p = POINT::default();
                        let _ = GetCursorPos(&mut p);
                        let dx = p.x - sx;
                        if dragging || dx.abs() > (4.0 * self.scale()) as i32 {
                            self.edge_drag.set(Some((sx, wx, true)));
                            self.edge_press_btn.set(None);
                            let mon = self.monitor_rect();
                            let mut rc = RECT::default();
                            let _ = GetWindowRect(self.edge, &mut rc);
                            let w = rc.right - rc.left;
                            let nx = (wx + dx).clamp(mon.left, (mon.right - w).max(mon.left));
                            let _ = SetWindowPos(self.edge, None, nx, mon.top, 0, 0, SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOSIZE);
                            let center = nx + w / 2 - mon.left;
                            self.req.borrow_mut().settings.edge_pos = center as f32 / (mon.right - mon.left).max(1) as f32;
                            return;
                        }
                    }
                    let h = self.edge_hit(x, y);
                    if self.edge_hover.get() != h {
                        self.edge_hover.set(h);
                        let _ = InvalidateRect(self.edge, None, false);
                    }
                }
                WM_LBUTTONDOWN => {
                    SetCapture(self.edge);
                    let mut p = POINT::default();
                    let _ = GetCursorPos(&mut p);
                    let mut rc = RECT::default();
                    let _ = GetWindowRect(self.edge, &mut rc);
                    self.edge_drag.set(Some((p.x, rc.left, false)));
                    self.edge_press_btn.set(self.edge_hit(x, y));
                    let _ = InvalidateRect(self.edge, None, false);
                }
                WM_LBUTTONUP => {
                    let _ = ReleaseCapture();
                    let drag = self.edge_drag.take();
                    let pressed = self.edge_press_btn.take();
                    let _ = InvalidateRect(self.edge, None, false);
                    if drag.is_some_and(|d| d.2) {
                        return;
                    }
                    let hit = self.edge_hit(x, y);
                    if hit.is_none() || hit != pressed {
                        return;
                    }
                    if !self.edge_open.get() {
                        self.edge_open.set(true);
                        self.edge_hover.set(None);
                        self.update_edge();
                        return;
                    }
                    let b = hit.unwrap();
                    let anchor = self.edge_screen_rect(b);
                    self.act(b, anchor);
                    // A finished action closes the panel (Collapse already did).
                    if self.edge_open.get() && b != Btn::Collapse && ui_alive() {
                        self.edge_open.set(false);
                        self.edge_hover.set(None);
                        self.update_edge();
                    }
                }
                WM_MOUSELEAVE => {
                    if self.edge_hover.take().is_some() {
                        let _ = InvalidateRect(self.edge, None, false);
                    }
                    if self.edge_open.get() && self.edge_drag.get().is_none() {
                        SetTimer(self.edge, 1, 700, None);
                    }
                }
                WM_TIMER => {
                    let _ = KillTimer(self.edge, 1);
                    let mut p = POINT::default();
                    let _ = GetCursorPos(&mut p);
                    let mut rc = RECT::default();
                    let _ = GetWindowRect(self.edge, &mut rc);
                    if self.edge_open.get() && !self.menu_open.get() && !inside(&rc, p.x, p.y) {
                        self.edge_open.set(false);
                        self.update_edge();
                    }
                }
                _ => {}
            }
        }
    }

    // ---- toast ------------------------------------------------------------------------

    pub(super) fn update_toast(&self) {
        unsafe {
            let notice = self.notice.borrow().as_ref().map(|(n, _)| n.clone());
            let show = notice.is_some() && IsWindowVisible(self.hwnd).as_bool() && !IsIconic(self.hwnd).as_bool();
            let Some(text) = notice.filter(|_| show) else {
                let _ = ShowWindow(self.bar, SW_HIDE);
                return;
            };
            *self.bar_label.borrow_mut() = text.clone();
            let s = self.scale();
            let bw = self.text_width(&text) + (36.0 * s) as i32;
            let bh = (32.0 * s) as i32;
            let mut vr = RECT::default();
            let _ = GetWindowRect(self.video_wnd, &mut vr);
            let x = vr.left + ((vr.right - vr.left) - bw) / 2;
            let top_gap = if self.fullscreen() { 30.0 } else { 12.0 };
            let y = vr.top + (top_gap * s) as i32;
            let _ = SetWindowPos(self.bar, None, x, y, bw, bh, SWP_NOACTIVATE | SWP_NOZORDER | SWP_SHOWWINDOW);
            if self.bar_size.get() != (bw, bh) {
                self.bar_size.set((bw, bh));
                let r = (14.0 * s) as i32;
                let rgn = CreateRoundRectRgn(0, 0, bw + 1, bh + 1, r, r);
                SetWindowRgn(self.bar, rgn, true);
            }
            let _ = InvalidateRect(self.bar, None, false);
        }
    }

    pub(super) fn paint_toast(&self, hwnd: HWND) {
        unsafe {
            paint_buffered(hwnd, None, |hdc, rc| {
                fill(hdc, &rc, DARK.bg);
                let old = SelectObject(hdc, self.font.get());
                text(hdc, &self.bar_label.borrow(), &rc, DARK.text, DT_CENTER);
                SelectObject(hdc, old);
            });
        }
    }
}

/// The window may be gone after an action (disconnect destroys it).
fn ui_alive() -> bool {
    ui().is_some_and(|u| unsafe { IsWindow(u.hwnd).as_bool() })
}
