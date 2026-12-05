//! uulan for macOS: the shared GPUI main window on top of the Swift host and viewer
//! (../host, linked as the static library UulanMac by build.rs; C interface in its FFI.swift).

use uulan_core::config::{Config, Settings};
use uulan_core::proto;
use uulan_core::session::{SessionCtl, SessionEnd, SessionRequest};
use uulan_core::session_ui::{self, Cmd, Viewer};
use uulan_ui::{HostBackend, Permission, Platform};
use serde_json::{json, Value};
use std::ffi::{c_char, c_void, CStr, CString};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

type EventCb = extern "C" fn(*mut c_void, *const c_char);

extern "C" {
    fn ls_init();
    fn ls_free(p: *mut c_char);
    fn ls_computer_name() -> *mut c_char;
    fn ls_interface_kinds() -> *mut c_char;
    fn ls_hevc_decode_supported() -> bool;
    fn ls_permissions() -> u32;
    fn ls_open_permission_settings(kind: i32);
    fn ls_host_start(port: u16, password: *const c_char, cb: EventCb, ctx: *mut c_void) -> *mut c_char;
    fn ls_host_stop();
    fn ls_host_disconnect();
    fn ls_host_set_password(password: *const c_char);
    fn ls_viewer_open(json: *const c_char, cb: EventCb, ctx: *mut c_void) -> u64;
    fn ls_viewer_close(id: u64);
    fn ls_viewer_command(id: u64, cmd: *const c_char);
    fn ls_viewer_set_ui(id: u64, ui_json: *const c_char);
    fn ls_viewer_reconnect(id: u64, params_json: *const c_char);
    fn ls_viewer_toast(id: u64, text: *const c_char);
    fn ls_viewer_send_combo(id: u64, scancodes_json: *const c_char);
}

/// Takes ownership of a string returned by the Swift side.
fn take(p: *mut c_char) -> Option<String> {
    if p.is_null() {
        return None;
    }
    let s = unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned();
    unsafe { ls_free(p) };
    Some(s)
}

fn cstr(s: &str) -> CString {
    CString::new(s.replace('\0', "")).unwrap_or_default()
}

/// Once, before the UI starts.
pub fn init() {
    unsafe { ls_init() };
    uulan_core::set_log_hook(|s| eprintln!("{s}"));
    let kinds = take(unsafe { ls_interface_kinds() }).unwrap_or_default();
    uulan_core::discovery::set_interface_kinds(
        kinds
            .lines()
            .filter_map(|l| l.split_once('='))
            .filter_map(|(n, k)| Some((n.to_string(), k.parse().ok()?)))
            .collect(),
    );
}

pub fn hevc_available() -> bool {
    unsafe { ls_hevc_decode_supported() }
}

pub fn platform() -> Platform {
    Platform {
        device_name: take(unsafe { ls_computer_name() }).unwrap_or_else(|| "Mac".into()),
        os: proto::OS_MAC,
        hevc_available: Arc::new(hevc_available),
        run_session: Arc::new(run_session),
        host: Some(Arc::new(MacHost)),
        session_command: Some(Arc::new(dispatch_app_command)),
    }
}

// ---- host ----

struct MacHost;

/// Where host status events go; replaced on every start.
static HOST_STATUS: Mutex<Option<Box<dyn Fn(Option<String>) + Send + Sync>>> = Mutex::new(None);

extern "C" fn host_event(_ctx: *mut c_void, json: *const c_char) {
    let v: Value = serde_json::from_slice(unsafe { CStr::from_ptr(json) }.to_bytes()).unwrap_or(Value::Null);
    if v["event"] == "host_status" {
        if let Some(f) = HOST_STATUS.lock().unwrap().as_ref() {
            f(v["peer"].as_str().map(str::to_string));
        }
    }
}

impl HostBackend for MacHost {
    fn start(&self, port: u16, password: &str, on_status: Box<dyn Fn(Option<String>) + Send + Sync>) -> anyhow::Result<()> {
        *HOST_STATUS.lock().unwrap() = Some(on_status);
        let pw = cstr(password);
        match take(unsafe { ls_host_start(port, pw.as_ptr(), host_event, std::ptr::null_mut()) }) {
            None => Ok(()),
            Some(e) => anyhow::bail!("无法开启被控端：{e}"),
        }
    }

    fn stop(&self) {
        unsafe { ls_host_stop() };
    }

    fn disconnect(&self) {
        unsafe { ls_host_disconnect() };
    }

    fn set_password(&self, password: &str) {
        let pw = cstr(password);
        unsafe { ls_host_set_password(pw.as_ptr()) };
    }

    fn permissions(&self) -> Vec<Permission> {
        let p = unsafe { ls_permissions() };
        vec![
            Permission { name: "屏幕录制", granted: p & 1 != 0, hint: "对方看不到这台 Mac 的画面" },
            Permission { name: "辅助功能", granted: p & 2 != 0, hint: "对方的键盘和鼠标操作无效" },
        ]
    }

    fn open_permission_settings(&self, index: usize) {
        unsafe { ls_open_permission_settings(index as i32) };
    }
}

// ---- viewer ----

/// The open viewer window, for the 远程 menu (0: none).
static ACTIVE_VIEWER: AtomicU64 = AtomicU64::new(0);
/// Event channel of the active Mac session so macOS app-menu commands go through the same
/// authoritative `session_ui` state machine as the in-session toolbar/menus.
/// Tagged with the session's serial so a session that ends doesn't clear a newer one's channel.
static ACTIVE_SESSION_TX: Mutex<Option<(u64, mpsc::Sender<Value>)>> = Mutex::new(None);
static SESSION_SERIAL: AtomicU64 = AtomicU64::new(1);

fn dispatch_app_command(cmd: &str) {
    let mapped = match cmd {
        "fullscreen" => Some(Cmd::Fullscreen),
        "game" => Some(Cmd::Game),
        "swap" => Some(Cmd::SwapCtrlCmd),
        "stats" => Some(Cmd::Stats),
        "toolbar" => Some(Cmd::Toolbar),
        "minimize" => Some(Cmd::Minimize),
        "close" | "disconnect" => Some(Cmd::Disconnect),
        "refresh" => Some(Cmd::Refresh),
        _ => None,
    };
    if let Some(c) = mapped {
        if let Some((_, tx)) = ACTIVE_SESSION_TX.lock().unwrap().as_ref() {
            if tx.send(json!({ "event": "cmd", "id": c.id() })).is_ok() {
                return;
            }
        }
    }
    let id = ACTIVE_VIEWER.load(Relaxed);
    if id != 0 {
        let c = cstr(cmd);
        unsafe { ls_viewer_command(id, c.as_ptr()) };
    }
}

/// Called by Swift from any thread; ctx is a Box<Sender>, freed with the last ("closed") event.
extern "C" fn viewer_event(ctx: *mut c_void, json: *const c_char) {
    let v: Value = serde_json::from_slice(unsafe { CStr::from_ptr(json) }.to_bytes()).unwrap_or(Value::Null);
    let last = v["event"] == "closed";
    let tx = ctx as *mut mpsc::Sender<Value>;
    unsafe {
        let _ = (*tx).send(v);
        if last {
            drop(Box::from_raw(tx));
        }
    }
}

fn viewer_params_json(req: &SessionRequest, game: bool) -> String {
    let p = req.params(game);
    json!({
        "host": req.addr,
        "port": req.port,
        "password": p.password,
        "width": p.width,
        "height": p.height,
        "fps": p.fps,
        "kbps": p.bitrate_kbps,
        "hevc": p.hevc,
        "audio": p.audio,
        "clipboard": p.clipboard,
        "display_id": p.display_id,
        "cursor_in_video": p.cursor_in_video,
        "swap_ctrl_cmd": req.settings.swap_ctrl_cmd,
        "show_stats": req.settings.show_stats,
        "show_toolbar": req.settings.show_toolbar,
        "edge_pos": req.settings.edge_pos,
        "fullscreen": req.settings.fullscreen,
    })
    .to_string()
}

fn save_settings(settings: &Settings) {
    let mut cfg = Config::load();
    cfg.settings = settings.clone();
    cfg.save();
}

struct MacSession {
    id: u64,
    req: SessionRequest,
    good: SessionRequest,
    good_game: bool,
    stream: Option<session_ui::Stream>,
    fullscreen: bool,
    game: bool,
    reconnecting: bool,
    again: bool,
    game_reconnect: bool,
}

fn params_key(p: &uulan_core::net::Params) -> (u16, u16, u16, u32, bool, bool, bool, u32, bool) {
    (p.width, p.height, p.fps, p.bitrate_kbps, p.hevc, p.audio, p.clipboard, p.display_id, p.cursor_in_video)
}

impl MacSession {
    fn new(id: u64, req: SessionRequest) -> Self {
        let fullscreen = req.settings.fullscreen;
        let good = req.clone();
        Self {
            id,
            req,
            good,
            good_game: false,
            stream: None,
            fullscreen,
            game: false,
            reconnecting: false,
            again: false,
            game_reconnect: false,
        }
    }

    fn push_ui(&self) {
        let st = session_ui::State {
            viewer: Viewer::Mac,
            settings: &self.req.settings,
            stream: self.stream.as_ref(),
            resolution_overridden: self.req.size_override.is_some(),
            hevc_available: self.req.hevc_available,
            fullscreen: self.fullscreen,
            game: self.game,
        };
        let j = cstr(&session_ui::ui_json(&st).to_string());
        unsafe { ls_viewer_set_ui(self.id, j.as_ptr()) };
    }

    fn toast(&self, msg: &str) {
        let s = cstr(msg);
        unsafe { ls_viewer_toast(self.id, s.as_ptr()) };
    }

    fn viewer_cmd(&self, cmd: &str) {
        let s = cstr(cmd);
        unsafe { ls_viewer_command(self.id, s.as_ptr()) };
    }

    fn start_reconnect(&mut self, for_game: bool) {
        if self.reconnecting {
            self.again = true;
            return;
        }
        self.reconnecting = true;
        self.game_reconnect = for_game;
        if !for_game {
            self.toast("正在应用新设置…");
        }
        let j = cstr(&viewer_params_json(&self.req, self.game));
        unsafe { ls_viewer_reconnect(self.id, j.as_ptr()) };
    }

    fn on_connected(&mut self, v: &Value, ctl: &SessionCtl, end: &mut SessionEnd, reconnected: bool) {
        let host_name = v["host_name"].as_str().unwrap_or("").to_string();
        let host_os = v["host_os"].as_u64().unwrap_or(proto::OS_MAC as u64) as u8;
        let display_id = v["display_id"].as_u64().unwrap_or(0) as u32;
        let width = v["width"].as_u64().unwrap_or(0) as u32;
        let height = v["height"].as_u64().unwrap_or(0) as u32;
        let fps = v["fps"].as_u64().unwrap_or(0) as u32;
        let kbps = v["kbps"].as_u64().unwrap_or(0) as u32;
        let hevc = v["hevc"].as_bool().unwrap_or(false);
        let displays: Vec<proto::DisplayInfo> = v["displays"]
            .as_array()
            .map(|a| {
                a.iter()
                    .map(|d| proto::DisplayInfo {
                        id: d["id"].as_u64().unwrap_or(0) as u32,
                        width: d["width"].as_u64().unwrap_or(0) as u16,
                        height: d["height"].as_u64().unwrap_or(0) as u16,
                        main: d["main"].as_bool().unwrap_or(false),
                        name: d["name"].as_str().unwrap_or("").to_string(),
                    })
                    .collect()
            })
            .unwrap_or_default();

        self.req.display_id = display_id;
        if let Some(d) = displays.iter().find(|d| d.id == display_id) {
            self.req.native = Some((d.width as u32, d.height as u32));
        }

        end.host_name = Some(host_name.clone());
        end.host_os = Some(host_os);
        end.display_id = display_id;
        end.displays = displays.clone();

        *ctl.status.lock().unwrap() = format!(
            "{} {}×{} @ {} fps · {} Mbit/s · {}",
            host_name,
            width,
            height,
            fps,
            kbps / 1000,
            if hevc { "HEVC" } else { "H.264" }
        );

        self.stream = Some(session_ui::Stream {
            host_name,
            host_os,
            width,
            height,
            fps,
            kbps,
            hevc,
            display_id,
            displays,
            decoder: None,
        });
        self.good = self.req.clone();
        self.good_game = self.game;

        let was_reconnecting = std::mem::replace(&mut self.reconnecting, false);
        let was_game = std::mem::replace(&mut self.game_reconnect, false);
        save_settings(&self.req.settings);
        self.push_ui();

        if !reconnected {
            ACTIVE_VIEWER.store(self.id, Relaxed);
            ctl.connected.store(true, Relaxed);
            ctl.notify();
        } else if was_reconnecting {
            if std::mem::replace(&mut self.again, false) {
                self.start_reconnect(false);
            } else if was_game {
                self.toast(if self.game {
                    "游戏模式：鼠标已锁定，⌃⌥⇧G 退出"
                } else {
                    "已退出游戏模式"
                });
            } else {
                self.toast(&format!(
                    "已切换：{}×{} @ {} fps · {}",
                    width,
                    height,
                    fps,
                    if hevc { "HEVC" } else { "H.264" }
                ));
            }
        }
    }

    fn on_reconnect_failed(&mut self, v: &Value) {
        self.reconnecting = false;
        self.again = false;
        self.game_reconnect = false;
        let restored = v["restored"].as_bool().unwrap_or(false);
        let err = v["error"].as_str().unwrap_or("连接失败");
        self.req = self.good.clone();
        if self.game != self.good_game {
            self.game = self.good_game;
            self.viewer_cmd(if self.game { "game_on" } else { "game_off" });
        }
        save_settings(&self.req.settings);
        self.push_ui();
        if restored {
            self.toast("新设置无法生效，已恢复原设置");
        } else {
            self.toast(&format!("切换失败：{err}"));
        }
    }

    fn on_cmd(&mut self, cmd: Cmd) {
        let before = params_key(&self.req.params(self.game));
        if let Some(need_reconnect) = session_ui::apply(cmd, &mut self.req.settings, self.game) {
            match cmd {
                Cmd::Resolution(_) => self.req.size_override = None,
                Cmd::Quality(_) => self.req.bitrate_override = None,
                Cmd::Stats => self.viewer_cmd(if self.req.settings.show_stats { "stats_on" } else { "stats_off" }),
                Cmd::SwapCtrlCmd => {
                    let effective = self.req.settings.swap_ctrl_cmd
                        && self.stream.as_ref().is_some_and(|s| s.host_os != proto::OS_MAC);
                    self.viewer_cmd(if effective { "swap_on" } else { "swap_off" });
                }
                Cmd::Clipboard => {
                    self.viewer_cmd(if self.req.settings.clipboard { "clipboard_on" } else { "clipboard_off" });
                }
                _ => {}
            }
            save_settings(&self.req.settings);
            self.push_ui();
            if need_reconnect && params_key(&self.req.params(self.game)) != before {
                self.start_reconnect(false);
            }
            return;
        }
        match cmd {
            Cmd::Display(k) => {
                let target = self.stream.as_ref().and_then(|s| s.displays.get(k)).cloned();
                if let Some(d) = target {
                    if self.req.display_id != d.id {
                        self.req.display_id = d.id;
                        self.req.native = Some((d.width as u32, d.height as u32));
                        self.push_ui();
                        self.start_reconnect(false);
                    }
                }
            }
            Cmd::Fullscreen => self.viewer_cmd("fullscreen"),
            Cmd::Game => {
                self.game = !self.game;
                self.viewer_cmd(if self.game { "game_on" } else { "game_off" });
                self.push_ui();
                if !self.req.settings.cursor_in_video {
                    // Do not mutate saved settings.cursor_in_video: req.params(self.game) ORs it.
                    self.start_reconnect(true);
                } else {
                    self.toast(if self.game {
                        "游戏模式：鼠标已锁定，⌃⌥⇧G 退出"
                    } else {
                        "已退出游戏模式"
                    });
                }
            }
            Cmd::Minimize => self.viewer_cmd("minimize"),
            Cmd::Disconnect => unsafe { ls_viewer_close(self.id) },
            Cmd::Refresh => self.viewer_cmd("refresh"),
            Cmd::Combo(k) => {
                let host_os = self.stream.as_ref().map_or(proto::OS_MAC, |s| s.host_os);
                if let Some(combo) = session_ui::combos(host_os).get(k) {
                    let j = cstr(&json!(combo.scancodes).to_string());
                    unsafe { ls_viewer_send_combo(self.id, j.as_ptr()) };
                }
            }
            _ => {}
        }
    }
}

/// One viewer session in a Swift window, from connect to close (on the session thread).
fn run_session(mut req: SessionRequest, ctl: SessionCtl) -> SessionEnd {
    req.resolve_native();
    let params = viewer_params_json(&req, false);
    let mut end = SessionEnd {
        settings: req.settings.clone(),
        display_id: req.display_id,
        host_name: None,
        displays: Vec::new(),
        host_os: None,
        error: None,
    };
    let (tx, rx) = mpsc::channel::<Value>();
    let serial = SESSION_SERIAL.fetch_add(1, Relaxed);
    *ACTIVE_SESSION_TX.lock().unwrap() = Some((serial, tx.clone()));
    let ctx = Box::into_raw(Box::new(tx)) as *mut c_void;
    let json = cstr(&params);
    let id = unsafe { ls_viewer_open(json.as_ptr(), viewer_event, ctx) };
    let mut sess = MacSession::new(id, req);
    *ctl.status.lock().unwrap() = format!("正在连接 {}…", sess.req.addr);
    let mut close_sent = false;
    loop {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(v) if v["event"] == "connected" => {
                sess.on_connected(&v, &ctl, &mut end, false);
            }
            Ok(v) if v["event"] == "reconnected" => {
                sess.on_connected(&v, &ctl, &mut end, true);
            }
            Ok(v) if v["event"] == "reconnect_failed" => {
                sess.on_reconnect_failed(&v);
            }
            Ok(v) if v["event"] == "cmd" => {
                if let Some(cmd) = v["id"].as_u64().and_then(|n| Cmd::from_id(n as u32)) {
                    sess.on_cmd(cmd);
                }
            }
            Ok(v) if v["event"] == "edge_pos" => {
                if let Some(pos) = v["pos"].as_f64() {
                    sess.req.settings.edge_pos = (pos as f32).clamp(0.0, 1.0);
                    save_settings(&sess.req.settings);
                }
            }
            Ok(v) if v["event"] == "window_state" => {
                let mut changed = false;
                if let Some(fs) = v["fullscreen"].as_bool() {
                    if sess.fullscreen != fs {
                        sess.fullscreen = fs;
                        sess.req.settings.fullscreen = fs;
                        save_settings(&sess.req.settings);
                        changed = true;
                    }
                }
                if let Some(g) = v["game"].as_bool() {
                    if sess.game != g {
                        sess.game = g;
                        changed = true;
                    }
                }
                if changed {
                    sess.push_ui();
                }
            }
            Ok(v) if v["event"] == "closed" => {
                end.error = v["error"].as_str().map(str::to_string);
                if let Some(pos) = v["edge_pos"].as_f64() {
                    sess.req.settings.edge_pos = (pos as f32).clamp(0.0, 1.0);
                }
                if let Some(b) = v["fullscreen"].as_bool() {
                    sess.req.settings.fullscreen = b;
                }
                if let Some(b) = v["show_stats"].as_bool() {
                    sess.req.settings.show_stats = b;
                }
                if let Some(b) = v["swap_ctrl_cmd"].as_bool() {
                    if sess.stream.as_ref().is_some_and(|s| s.host_os != proto::OS_MAC) {
                        sess.req.settings.swap_ctrl_cmd = b;
                    }
                }
                end.settings = sess.req.settings.clone();
                end.display_id = sess.req.display_id;
                break;
            }
            Ok(_) => {}
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if !close_sent && ctl.stop.load(Relaxed) {
                    close_sent = true;
                    unsafe { ls_viewer_close(id) };
                }
            }
            // The callback owns the sender until "closed"; this can't happen before that.
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    {
        let mut active = ACTIVE_SESSION_TX.lock().unwrap();
        if active.as_ref().is_some_and(|(s, _)| *s == serial) {
            *active = None;
        }
    }
    let _ = ACTIVE_VIEWER.compare_exchange(id, 0, Relaxed, Relaxed);
    end
}
