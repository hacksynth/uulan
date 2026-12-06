//! Linux remote-desktop viewer window:
//! X11 / XWayland native window (`x11rb`) + MIT-SHM presentation + hardware-first GStreamer
//! H.264/HEVC decode + XRender local hardware cursor + PulseAudio/PipeWire audio + clipboard sync
//! + game mode (pointer grab + relative motion) + borderless fullscreen + hotkeys.

mod cursor;
mod decoder;

use crate::linux::audio::Player;
use crate::linux::clipboard::Clipboard;
use crate::linux::keymap;
use crate::net::{self, now_us, Client, Closer, Event, InputSender, SessionInfo, Stats};
use crate::proto::OS_MAC;
use crate::session::{bye_message, SessionCtl, SessionEnd, SessionRequest};
use crate::session_ui::{self, Action, Cmd};
use anyhow::{Context, Result};
use cursor::CursorManager;
use decoder::{DecodedFrame, Decoder};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;
use std::time::{Duration, Instant};
use x11rb::connection::Connection;
use x11rb::protocol::shm::ConnectionExt as _;
use x11rb::protocol::xproto::{ConnectionExt as _, *};
use x11rb::protocol::Event as XEvent;
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

pub fn hevc_available() -> bool {
    crate::linux::gst::hevc_decoder_available()
}

struct ShmFb {
    seg: u32,
    ptr: *mut u8,
    width: u32,
    height: u32,
    size: usize,
}

impl ShmFb {
    fn new(conn: &RustConnection, width: u32, height: u32) -> Option<Self> {
        let size = (width as usize).checked_mul(height as usize)?.checked_mul(4)?;
        if size == 0 {
            return None;
        }
        let shmid = unsafe { libc::shmget(libc::IPC_PRIVATE, size, libc::IPC_CREAT | 0o600) };
        if shmid < 0 {
            return None;
        }
        let ptr = unsafe { libc::shmat(shmid, std::ptr::null(), 0) };
        unsafe {
            libc::shmctl(shmid, libc::IPC_RMID, std::ptr::null_mut());
        }
        if ptr == (-1isize) as *mut libc::c_void {
            return None;
        }
        let Ok(seg) = conn.generate_id() else {
            unsafe { libc::shmdt(ptr); }
            return None;
        };
        if conn.shm_attach(seg, shmid as u32, false).and_then(|c| c.check().map_err(Into::into)).is_err() {
            unsafe { libc::shmdt(ptr); }
            return None;
        }
        Some(ShmFb { seg, ptr: ptr as *mut u8, width, height, size })
    }

    fn slice_mut(&mut self) -> &mut [u8] {
        unsafe { std::slice::from_raw_parts_mut(self.ptr, self.size) }
    }

    fn destroy(self, conn: &RustConnection) {
        let _ = conn.shm_detach(self.seg);
        let _ = conn.flush();
        unsafe {
            libc::shmdt(self.ptr as *const libc::c_void);
        }
    }
}

struct Atoms {
    wm_protocols: Atom,
    wm_delete_window: Atom,
    net_wm_name: Atom,
    utf8_string: Atom,
    net_wm_state: Atom,
    net_wm_state_fullscreen: Atom,
}

impl Atoms {
    fn intern(conn: &RustConnection) -> Result<Self> {
        let get = |name: &[u8]| -> Result<Atom> { Ok(conn.intern_atom(false, name)?.reply()?.atom) };
        Ok(Atoms {
            wm_protocols: get(b"WM_PROTOCOLS")?,
            wm_delete_window: get(b"WM_DELETE_WINDOW")?,
            net_wm_name: get(b"_NET_WM_NAME")?,
            utf8_string: get(b"UTF8_STRING")?,
            net_wm_state: get(b"_NET_WM_STATE")?,
            net_wm_state_fullscreen: get(b"_NET_WM_STATE_FULLSCREEN")?,
        })
    }
}

struct ViewerWindow {
    conn: RustConnection,
    root: Window,
    win: Window,
    gc: Gcontext,
    depth: u8,
    atoms: Atoms,
    width: u32,
    height: u32,
    fullscreen: bool,
    game: bool,
    cursors: CursorManager,
    fb: Option<ShmFb>,
    fallback_buf: Vec<u8>,
    video_rect: (u32, u32, u32, u32), // x, y, w, h
    ignore_warp: bool,
}

impl ViewerWindow {
    fn new(width: u32, height: u32, title: &str, fullscreen: bool) -> Result<Self> {
        let (conn, screen_num) = x11rb::connect(None).context("无法连接 X11 显示服务器（请确认已设置 DISPLAY 或启用 XWayland）")?;
        let screen = &conn.setup().roots[screen_num];
        let root = screen.root;
        let depth = screen.root_depth;
        let win = conn.generate_id()?;
        let gc = conn.generate_id()?;
        let atoms = Atoms::intern(&conn)?;

        let init_w = width.clamp(640, (screen.width_in_pixels as u32).saturating_sub(80).max(640));
        let init_h = height.clamp(400, (screen.height_in_pixels as u32).saturating_sub(80).max(400));

        let mask = EventMask::EXPOSURE
            | EventMask::STRUCTURE_NOTIFY
            | EventMask::KEY_PRESS
            | EventMask::KEY_RELEASE
            | EventMask::BUTTON_PRESS
            | EventMask::BUTTON_RELEASE
            | EventMask::POINTER_MOTION
            | EventMask::FOCUS_CHANGE;

        conn.create_window(
            depth,
            win,
            root,
            0,
            0,
            init_w as u16,
            init_h as u16,
            0,
            WindowClass::INPUT_OUTPUT,
            screen.root_visual,
            &CreateWindowAux::new().background_pixel(screen.black_pixel).event_mask(mask),
        )?;
        conn.create_gc(gc, win, &CreateGCAux::new().graphics_exposures(0))?;
        conn.change_property32(PropMode::REPLACE, win, atoms.wm_protocols, AtomEnum::ATOM, &[atoms.wm_delete_window])?;
        conn.map_window(win)?;
        conn.flush()?;

        let cursors = CursorManager::new(&conn, win);
        let fb = ShmFb::new(&conn, init_w, init_h);
        let mut vw = ViewerWindow {
            conn,
            root,
            win,
            gc,
            depth,
            atoms,
            width: init_w,
            height: init_h,
            fullscreen: false,
            game: false,
            cursors,
            fb,
            fallback_buf: Vec::new(),
            video_rect: (0, 0, init_w, init_h),
            ignore_warp: false,
        };
        vw.set_title(title);
        if fullscreen {
            vw.set_fullscreen(true);
        }
        Ok(vw)
    }

    fn set_title(&self, title: &str) {
        let _ = self.conn.change_property8(PropMode::REPLACE, self.win, AtomEnum::WM_NAME, AtomEnum::STRING, title.as_bytes());
        let _ = self.conn.change_property8(PropMode::REPLACE, self.win, self.atoms.net_wm_name, self.atoms.utf8_string, title.as_bytes());
        let _ = self.conn.flush();
    }

    fn set_fullscreen(&mut self, on: bool) {
        if self.fullscreen == on {
            return;
        }
        self.fullscreen = on;
        let ev = ClientMessageEvent::new(
            32,
            self.win,
            self.atoms.net_wm_state,
            [if on { 1 } else { 0 }, self.atoms.net_wm_state_fullscreen, 0, 1, 0],
        );
        let _ = self.conn.send_event(
            false,
            self.root,
            EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
            ev,
        );
        let _ = self.conn.flush();
    }

    fn minimize(&self) {
        let ev = ClientMessageEvent::new(
            32,
            self.win,
            self.conn.intern_atom(false, b"WM_CHANGE_STATE").ok().and_then(|c| c.reply().ok()).map_or(0, |r| r.atom),
            [3, 0, 0, 0, 0], // IconicState = 3
        );
        if ev.type_ != 0 {
            let _ = self.conn.send_event(
                false,
                self.root,
                EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
                ev,
            );
            let _ = self.conn.flush();
        }
    }

    fn set_game_mode(&mut self, on: bool, cursor_in_video: bool) {
        if self.game == on {
            return;
        }
        self.game = on;
        if on {
            let _ = self.conn.grab_pointer(
                true,
                self.win,
                EventMask::POINTER_MOTION | EventMask::BUTTON_PRESS | EventMask::BUTTON_RELEASE,
                GrabMode::ASYNC,
                GrabMode::ASYNC,
                self.win,
                x11rb::NONE,
                x11rb::CURRENT_TIME,
            );
            self.warp_to_center();
        } else {
            let _ = self.conn.ungrab_pointer(x11rb::CURRENT_TIME);
        }
        self.cursors.apply(&self.conn, self.win, on || cursor_in_video);
        let _ = self.conn.flush();
    }

    fn warp_to_center(&mut self) {
        self.ignore_warp = true;
        let cx = (self.width / 2) as i16;
        let cy = (self.height / 2) as i16;
        let _ = self.conn.warp_pointer(x11rb::NONE, self.win, 0, 0, 0, 0, cx, cy);
        let _ = self.conn.flush();
    }

    fn resize_fb(&mut self, w: u32, h: u32) {
        if w == 0 || h == 0 {
            return;
        }
        self.width = w;
        self.height = h;
        if let Some(old) = self.fb.take() {
            old.destroy(&self.conn);
        }
        self.fb = ShmFb::new(&self.conn, w, h);
    }

    /// Blits a decoded BGRx frame into the window with aspect-ratio letterboxing.
    fn present(&mut self, frame: &DecodedFrame) {
        let (ww, wh) = (self.width, self.height);
        if ww == 0 || wh == 0 || frame.width == 0 || frame.height == 0 {
            return;
        }
        let rect = fit_rect(ww, wh, frame.width, frame.height);
        self.video_rect = rect;

        let stride_dst = (ww as usize) * 4;
        let needed = stride_dst * (wh as usize);

        if let Some(fb) = self.fb.as_mut() {
            if fb.width == ww && fb.height == wh {
                let dst = fb.slice_mut();
                blit_bgrx(dst, ww, wh, &frame.bgrx, frame.width, frame.height, rect);
                let _ = self.conn.shm_put_image(
                    self.win,
                    self.gc,
                    ww as u16,
                    wh as u16,
                    0,
                    0,
                    ww as u16,
                    wh as u16,
                    0,
                    0,
                    self.depth,
                    ImageFormat::Z_PIXMAP.into(),
                    false,
                    fb.seg,
                    0,
                );
                let _ = self.conn.flush();
                return;
            }
        }

        if self.fallback_buf.len() != needed {
            self.fallback_buf.resize(needed, 0);
        }
        blit_bgrx(&mut self.fallback_buf, ww, wh, &frame.bgrx, frame.width, frame.height, rect);
        // X11 PutImage has a max request length (~16 MiB with BigRequests); split into bands for safety.
        let rows_per_band = ((1024 * 1024) / stride_dst.max(4)).clamp(1, wh as usize);
        let mut y = 0usize;
        while y < wh as usize {
            let h = rows_per_band.min(wh as usize - y);
            let slice = &self.fallback_buf[y * stride_dst..(y + h) * stride_dst];
            let _ = self.conn.put_image(
                ImageFormat::Z_PIXMAP,
                self.win,
                self.gc,
                ww as u16,
                h as u16,
                0,
                y as i16,
                0,
                self.depth,
                slice,
            );
            y += h;
        }
        let _ = self.conn.flush();
    }

    fn norm_pos(&self, x: i16, y: i16) -> (u16, u16) {
        let (rx, ry, rw, rh) = self.video_rect;
        let fx = ((x as i32 - rx as i32) as f64 / rw.max(1) as f64).clamp(0.0, 1.0);
        let fy = ((y as i32 - ry as i32) as f64 / rh.max(1) as f64).clamp(0.0, 1.0);
        ((fx * 65535.0).round() as u16, (fy * 65535.0).round() as u16)
    }
}

impl Drop for ViewerWindow {
    fn drop(&mut self) {
        let _ = self.conn.ungrab_pointer(x11rb::CURRENT_TIME);
        if let Some(fb) = self.fb.take() {
            fb.destroy(&self.conn);
        }
        self.cursors.destroy(&self.conn);
        let _ = self.conn.free_gc(self.gc);
        let _ = self.conn.destroy_window(self.win);
        let _ = self.conn.flush();
    }
}

fn fit_rect(win_w: u32, win_h: u32, src_w: u32, src_h: u32) -> (u32, u32, u32, u32) {
    let scale = (win_w as f64 / src_w as f64).min(win_h as f64 / src_h as f64);
    let dw = ((src_w as f64 * scale).round() as u32).clamp(1, win_w);
    let dh = ((src_h as f64 * scale).round() as u32).clamp(1, win_h);
    let dx = (win_w - dw) / 2;
    let dy = (win_h - dh) / 2;
    (dx, dy, dw, dh)
}

fn blit_bgrx(dst: &mut [u8], dst_w: u32, dst_h: u32, src: &[u8], src_w: u32, src_h: u32, rect: (u32, u32, u32, u32)) {
    let (rx, ry, rw, rh) = rect;
    let dst_stride = (dst_w as usize) * 4;
    let src_stride = (src_w as usize) * 4;

    // Clear letterbox bars if any.
    if ry > 0 {
        dst[..ry as usize * dst_stride].fill(0);
    }
    if ry + rh < dst_h {
        dst[(ry + rh) as usize * dst_stride..].fill(0);
    }

    if rw == src_w && rh == src_h {
        // Fast 1:1 row copy (steady-state when viewport matches stream size).
        for y in 0..rh as usize {
            let dy = (ry as usize + y) * dst_stride;
            if rx > 0 {
                dst[dy..dy + rx as usize * 4].fill(0);
            }
            let d_start = dy + rx as usize * 4;
            let s_start = y * src_stride;
            dst[d_start..d_start + src_stride].copy_from_slice(&src[s_start..s_start + src_stride]);
            if rx + rw < dst_w {
                dst[d_start + src_stride..dy + dst_stride].fill(0);
            }
        }
        return;
    }

    // Nearest-neighbor integer scaling for smooth resize / fullscreen transitions.
    let x_map: Vec<usize> = (0..rw as usize).map(|x| ((x as u64 * src_w as u64) / rw as u64) as usize * 4).collect();
    for y in 0..rh as usize {
        let sy = ((y as u64 * src_h as u64) / rh as u64) as usize;
        let s_row = &src[sy * src_stride..(sy + 1) * src_stride];
        let dy = (ry as usize + y) * dst_stride;
        if rx > 0 {
            dst[dy..dy + rx as usize * 4].fill(0);
        }
        let d_row = &mut dst[dy + rx as usize * 4..dy + (rx + rw) as usize * 4];
        for (x, &sx) in x_map.iter().enumerate() {
            let d = x * 4;
            d_row[d..d + 4].copy_from_slice(&s_row[sx..sx + 4]);
        }
        if rx + rw < dst_w {
            dst[dy + (rx + rw) as usize * 4..dy + dst_stride].fill(0);
        }
    }
}

struct ActiveConn {
    info: SessionInfo,
    input: Arc<InputSender>,
    stats: Arc<Stats>,
    events: Receiver<Event>,
    decoded_rx: Receiver<DecodedFrame>,
    decoder_name: String,
    _audio: Option<Player>,
    clipboard: Option<Arc<Clipboard>>,
    decode_stop: Arc<std::sync::atomic::AtomicBool>,
    _closer: Closer,
}

impl ActiveConn {
    fn connect(req: &SessionRequest, game: bool, viewport: Option<(u16, u16)>) -> Result<Self> {
        let mut params = req.params(game);
        params.viewport = viewport;
        let client = net::connect(&req.addr, req.port, &params)?;
        let mut dec = Decoder::new(client.info.hevc)?;
        let decoder_name = dec.name.clone();
        client.signal_video_ready();

        let Client { info, input, stats, audio: audio_q, frames, events, closer } = client;
        let audio = info.audio.then(|| Player::start(audio_q));
        let clipboard = if info.clipboard {
            let inp = input.clone();
            Some(Clipboard::start(move |text| inp.clipboard(&text)))
        } else {
            None
        };

        let (tx, rx) = channel::<DecodedFrame>();
        let decode_stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (st2, stats2, inp2) = (decode_stop.clone(), stats.clone(), input.clone());
        std::thread::Builder::new().name("linux-decode".into()).spawn(move || {
            while !st2.load(Relaxed) {
                let frame = match frames.recv_timeout(Duration::from_millis(50)) {
                    Ok(f) => f,
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                };
                match dec.decode(&frame) {
                    Ok(Some(pic)) => {
                        stats2.record_decode(pic.decode_us);
                        if tx.send(pic).is_err() {
                            break;
                        }
                    }
                    Ok(None) => {}
                    Err(_) => {
                        let _ = inp2.request_keyframe_throttled();
                    }
                }
            }
        })?;

        Ok(ActiveConn {
            info,
            input,
            stats,
            events,
            decoded_rx: rx,
            decoder_name,
            _audio: audio,
            clipboard,
            decode_stop,
            _closer: closer,
        })
    }
}

impl Drop for ActiveConn {
    fn drop(&mut self) {
        self.decode_stop.store(true, Relaxed);
    }
}

pub fn run_session(mut req: SessionRequest, ctl: SessionCtl) -> SessionEnd {
    req.resolve_native();
    let mut end = SessionEnd {
        settings: req.settings.clone(),
        display_id: req.display_id,
        host_name: None,
        displays: Vec::new(),
        host_os: None,
        error: None,
    };

    let mut game = false;
    let mut conn = match ActiveConn::connect(&req, game, None) {
        Ok(c) => c,
        Err(e) => {
            end.error = Some(format!("{e:#}"));
            return end;
        }
    };

    let info = conn.info.clone();
    end.host_name = Some(info.host_name.clone());
    end.displays = info.displays.clone();
    end.host_os = Some(info.host_os);
    end.display_id = info.display_id;

    let title = format!("uulan — {} ({}×{})", info.host_name, info.width, info.height);
    let mut win = match ViewerWindow::new(info.width, info.height, &title, req.settings.fullscreen) {
        Ok(w) => w,
        Err(e) => {
            end.error = Some(format!("{e:#}"));
            return end;
        }
    };
    win.cursors.apply(&win.conn, win.win, req.settings.cursor_in_video);
    *ctl.status.lock().unwrap() = format!(
        "已连接 {}：{}×{} @{} {} ({})",
        info.host_name,
        info.width,
        info.height,
        info.fps,
        if info.hevc { "HEVC" } else { "H.264" },
        conn.decoder_name
    );
    ctl.connected.store(true, Relaxed);
    ctl.notify();

    let mut last_frame: Option<DecodedFrame> = None;
    let mut last_stats = Instant::now();
    let mut resize_dirty: Option<Instant> = None;
    let mut mods_ctrl = false;
    let mut mods_alt = false;
    let mut mods_shift = false;
    let mut reconnect_now = false;

    loop {
        if ctl.stop.load(Relaxed) {
            break;
        }

        if reconnect_now {
            reconnect_now = false;
            let vp = Some((win.width.min(u16::MAX as u32) as u16, win.height.min(u16::MAX as u32) as u16));
            drop(conn);
            match ActiveConn::connect(&req, game, vp) {
                Ok(c) => {
                    end.display_id = c.info.display_id;
                    end.displays = c.info.displays.clone();
                    end.host_name = Some(c.info.host_name.clone());
                    end.host_os = Some(c.info.host_os);
                    win.cursors.apply(&win.conn, win.win, game || req.settings.cursor_in_video);
                    conn = c;
                }
                Err(e) => {
                    end.error = Some(format!("重连失败：{e:#}"));
                    break;
                }
            }
        }

        // 1. Drain network events (cursor shapes, clipboard, disconnect, bye).
        let mut net_ended: Option<String> = None;
        while let Ok(ev) = conn.events.try_recv() {
            match ev {
                Event::CursorShape { id, hot_x, hot_y, w, h, bgra } => {
                    win.cursors.set_shape(&win.conn, win.win, id, hot_x, hot_y, w, h, &bgra);
                    if !game && !req.settings.cursor_in_video {
                        win.cursors.apply(&win.conn, win.win, false);
                    }
                }
                Event::CursorSet(id) => {
                    win.cursors.select(id);
                    if !game && !req.settings.cursor_in_video {
                        win.cursors.apply(&win.conn, win.win, false);
                    }
                }
                Event::Clipboard(text) => {
                    if let Some(cb) = &conn.clipboard {
                        cb.apply(text);
                    }
                }
                Event::Bye(code) => {
                    net_ended = Some(bye_message(code).to_string());
                }
                Event::Disconnected(why) => {
                    net_ended = Some(format!("连接已断开：{why}"));
                }
                Event::StreamTargets { .. } => {}
            }
        }
        if let Some(err) = net_ended {
            end.error = Some(err);
            break;
        }

        // 2. Drain X11 window & input events.
        let mut should_close = false;
        while let Ok(Some(ev)) = win.conn.poll_for_event() {
            match ev {
                XEvent::ClientMessage(cm) => {
                    if cm.type_ == win.atoms.wm_protocols && cm.data.as_data32()[0] == win.atoms.wm_delete_window {
                        should_close = true;
                    }
                }
                XEvent::ConfigureNotify(cfg) => {
                    let (nw, nh) = (cfg.width as u32, cfg.height as u32);
                    if nw != win.width || nh != win.height {
                        win.resize_fb(nw, nh);
                        resize_dirty = Some(Instant::now());
                        if let Some(f) = &last_frame {
                            win.present(f);
                        }
                    }
                }
                XEvent::Expose(_) => {
                    if let Some(f) = &last_frame {
                        win.present(f);
                    }
                }
                XEvent::UnmapNotify(_) => conn.input.set_visible(false),
                XEvent::MapNotify(_) => conn.input.set_visible(true),
                XEvent::FocusOut(_) => {
                    mods_ctrl = false;
                    mods_alt = false;
                    mods_shift = false;
                    conn.input.release_all();
                    if game {
                        game = false;
                        win.set_game_mode(false, req.settings.cursor_in_video);
                        reconnect_now = true;
                    }
                }
                XEvent::KeyPress(kp) => {
                    if let Some(sc) = keymap::x11_keycode_to_scancode(kp.detail) {
                        update_mods(sc, true, &mut mods_ctrl, &mut mods_alt, &mut mods_shift);
                        if mods_ctrl && mods_alt && mods_shift {
                            if let Some(letter) = keymap::scancode_hotkey_letter(sc) {
                                if let Some(act) = session_ui::hotkey(letter) {
                                    match act {
                                        Action::Cmd(Cmd::Fullscreen) => {
                                            let fs = !win.fullscreen;
                                            win.set_fullscreen(fs);
                                            req.settings.fullscreen = fs;
                                        }
                                        Action::Cmd(Cmd::Game) => {
                                            game = !game;
                                            win.set_game_mode(game, req.settings.cursor_in_video);
                                            reconnect_now = true;
                                        }
                                        Action::Cmd(Cmd::Stats) => {
                                            req.settings.show_stats = !req.settings.show_stats;
                                        }
                                        Action::Cmd(Cmd::Toolbar) => {
                                            req.settings.show_toolbar = !req.settings.show_toolbar;
                                        }
                                        Action::Cmd(Cmd::Minimize) => {
                                            conn.input.release_all();
                                            win.minimize();
                                        }
                                        Action::Cmd(Cmd::Disconnect) => should_close = true,
                                        Action::OpenMenu => {
                                            // Cycle Swap Ctrl/Cmd quickly if Mac host, else request keyframe refresh.
                                            if conn.info.host_os == OS_MAC {
                                                req.settings.swap_ctrl_cmd = !req.settings.swap_ctrl_cmd;
                                                conn.input.swap_ctrl_cmd.store(req.settings.swap_ctrl_cmd, Relaxed);
                                            } else {
                                                conn.input.request_keyframe();
                                            }
                                        }
                                        _ => {}
                                    }
                                    continue;
                                }
                            }
                            // Ctrl+Alt+Shift+1..9 switches host displays on multi-monitor hosts.
                            if (0x0002..=0x000A).contains(&sc) {
                                let idx = (sc - 0x0002) as usize;
                                if let Some(d) = conn.info.displays.get(idx) {
                                    if d.id != req.display_id {
                                        req.display_id = d.id;
                                        reconnect_now = true;
                                    }
                                }
                                continue;
                            }
                        }
                        conn.input.key(sc, true);
                    }
                }
                XEvent::KeyRelease(kr) => {
                    if let Some(sc) = keymap::x11_keycode_to_scancode(kr.detail) {
                        update_mods(sc, false, &mut mods_ctrl, &mut mods_alt, &mut mods_shift);
                        conn.input.key(sc, false);
                    }
                }
                XEvent::MotionNotify(m) => {
                    if game {
                        let cx = (win.width / 2) as i16;
                        let cy = (win.height / 2) as i16;
                        if win.ignore_warp && m.event_x == cx && m.event_y == cy {
                            win.ignore_warp = false;
                        } else {
                            let dx = m.event_x - cx;
                            let dy = m.event_y - cy;
                            if dx != 0 || dy != 0 {
                                conn.input.mouse_relative(dx as i32, dy as i32);
                                win.warp_to_center();
                            }
                        }
                    } else {
                        let (nx, ny) = win.norm_pos(m.event_x, m.event_y);
                        conn.input.mouse_move(nx, ny);
                    }
                }
                XEvent::ButtonPress(b) => {
                    match b.detail {
                        4 => conn.input.scroll(0, 120),
                        5 => conn.input.scroll(0, -120),
                        6 => conn.input.scroll(-120, 0),
                        7 => conn.input.scroll(120, 0),
                        detail => {
                            if let Some(btn) = x11_button(detail) {
                                if game {
                                    conn.input.mouse_button_here(btn, true);
                                } else {
                                    let (nx, ny) = win.norm_pos(b.event_x, b.event_y);
                                    conn.input.mouse_button(btn, true, nx, ny);
                                }
                            }
                        }
                    }
                }
                XEvent::ButtonRelease(b) => {
                    if let Some(btn) = x11_button(b.detail) {
                        if game {
                            conn.input.mouse_button_here(btn, false);
                        } else {
                            let (nx, ny) = win.norm_pos(b.event_x, b.event_y);
                            conn.input.mouse_button(btn, false, nx, ny);
                        }
                    }
                }
                _ => {}
            }
        }
        if should_close {
            break;
        }

        // Debounced viewport reporting so the host adjusts stream size to match the window 1:1.
        if let Some(t) = resize_dirty {
            if t.elapsed() >= Duration::from_millis(250) {
                resize_dirty = None;
                conn.input.viewport(win.width, win.height);
            }
        }

        // 3. Present the latest decoded frame (skip older queued frames to keep latency minimal).
        let mut latest = None;
        while let Ok(f) = conn.decoded_rx.try_recv() {
            latest = Some(f);
        }
        if latest.is_none() {
            if let Ok(f) = conn.decoded_rx.recv_timeout(Duration::from_millis(4)) {
                latest = Some(f);
            }
        }
        if let Some(frame) = latest {
            let t0 = now_us();
            win.present(&frame);
            let present_us = now_us().saturating_sub(t0);
            conn.stats.record_present(present_us);
            if let Some(cap_us) = frame.capture_us {
                conn.stats.record_end_to_end(now_us().saturating_sub(cap_us));
            }
            conn.stats.record_rendered();
            last_frame = Some(frame);
        }

        // 4. Update titlebar stats every 500 ms.
        if last_stats.elapsed() >= Duration::from_millis(500) {
            let dt = last_stats.elapsed().as_secs_f64();
            last_stats = Instant::now();
            let s = conn.stats.take();
            let fps = s.frames as f64 / dt;
            let mbps = s.bytes as f64 * 8.0 / dt / 1e6;
            let i = &conn.info;
            let mode = if game { " [游戏模式]" } else { "" };
            let title = if req.settings.show_stats {
                format!(
                    "uulan — {}{} · {}×{} {} · {:.0} fps · {:.1} Mbit/s · RTT {:.1} ms · 延迟 {:.1} ms ({})",
                    i.host_name,
                    mode,
                    i.width,
                    i.height,
                    if i.hevc { "HEVC" } else { "H.264" },
                    fps,
                    mbps,
                    s.rtt_ms,
                    s.latency_avg_ms,
                    conn.decoder_name
                )
            } else {
                format!("uulan — {}{}", i.host_name, mode)
            };
            win.set_title(&title);
            *ctl.status.lock().unwrap() = format!(
                "{} · {:.0} fps · {:.1} Mbit/s · RTT {:.1} ms · 延迟 {:.1} ms",
                i.host_name, fps, mbps, s.rtt_ms, s.latency_avg_ms
            );
            ctl.notify();
        }
    }

    end.settings = req.settings;
    end
}

fn update_mods(sc: u16, down: bool, ctrl: &mut bool, alt: &mut bool, shift: &mut bool) {
    match sc {
        0x001D | 0xE01D => *ctrl = down,
        0x0038 | 0xE038 => *alt = down,
        0x002A | 0x0036 => *shift = down,
        _ => {}
    }
}

fn x11_button(detail: u8) -> Option<u8> {
    match detail {
        1 => Some(0), // left
        3 => Some(1), // right
        2 => Some(2), // middle
        8 => Some(3), // X1
        9 => Some(4), // X2
        _ => None,
    }
}
