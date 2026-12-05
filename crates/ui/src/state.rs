//! Application state shared by the main window and the tray: settings, discovered devices,
//! the running viewer session and this computer's host.

use crate::{HostBackend, Launch, Platform};
use futures::{channel::mpsc, StreamExt};
use gpui_kit::*;
use uulan_core::config::{new_password, unix_now, Config, SavedHost};
use uulan_core::discovery::{self, Found};
use uulan_core::proto::DEFAULT_PORT;
use uulan_core::session::{SessionCtl, SessionEnd, SessionRequest};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Page {
    Devices,
    Host,
    Settings,
    About,
}

/// Something that happened off the main thread (or in the tray).
pub enum Msg {
    Found(Vec<Found>),
    Scanning(bool),
    Hevc(bool),
    /// The running session changed (connected / status line).
    Wake,
    SessionDone(SessionEnd),
    HostStatus(Option<String>),
    Tray(TrayCmd),
}

#[derive(Clone, Copy, Debug)]
pub enum TrayCmd {
    ShowWindow,
    ToggleHost,
    CopyHostInfo,
    Disconnect,
    Quit,
}

pub struct Running {
    pub ctl: SessionCtl,
    pub addr: String,
    pub port: u16,
    pub password: String,
    pub remember: bool,
}

impl Running {
    pub fn connected(&self) -> bool {
        self.ctl.connected.load(Relaxed)
    }
}

pub struct Message {
    pub error: bool,
    pub text: String,
}

/// LAN discovery on a background thread, paused while a session runs.
struct Scanner {
    paused: Arc<AtomicBool>,
    kick: Arc<AtomicBool>,
    /// Recently used hosts, probed by unicast too: a broadcast reply can be dropped by a
    /// firewall (e.g. a network marked Public on Windows) while a direct request/reply passes.
    saved: Arc<Mutex<Vec<(String, u16)>>>,
}

impl Scanner {
    fn spawn(port: u16, tx: mpsc::UnboundedSender<Msg>) -> Scanner {
        let s = Scanner { paused: Arc::default(), kick: Arc::default(), saved: Arc::default() };
        let (paused, kick, saved) = (s.paused.clone(), s.kick.clone(), s.saved.clone());
        let _ = std::thread::Builder::new().name("discovery".into()).spawn(move || loop {
            if !paused.load(Relaxed) {
                let _ = tx.unbounded_send(Msg::Scanning(true));
                let mut f = discovery::discover(port, Duration::from_millis(800));
                let probes = saved.lock().unwrap().clone();
                for (addr, port) in probes {
                    if f.iter().any(|x| x.addr.to_string() == addr && x.port == port) {
                        continue;
                    }
                    if let Some(p) = discovery::probe(&addr, port, Duration::from_millis(450)) {
                        if !f.iter().any(|x| x.addr == p.addr && x.port == p.port) {
                            f.push(p);
                        }
                    }
                }
                discovery::finish(&mut f);
                if tx.unbounded_send(Msg::Found(f)).is_err() {
                    return;
                }
                let _ = tx.unbounded_send(Msg::Scanning(false));
            }
            for _ in 0..40 {
                if kick.swap(false, Relaxed) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        });
        s
    }
}

pub struct AppState {
    pub platform: Platform,
    pub cfg: Config,
    pub page: Page,
    pub found: Vec<Found>,
    pub scanning: bool,
    scanner: Scanner,
    pub hevc: Option<bool>,
    pub running: Option<Running>,
    pub message: Option<Message>,
    /// Display picked for the next connection (0 = the host's main display).
    pub display_id: u32,
    pub remember: bool,
    /// The host is listening.
    pub host_on: bool,
    /// Current viewer of this computer.
    pub host_peer: Option<String>,
    pub host_error: Option<String>,
    /// Bumped when a session connects or ends, so windows can minimize / come back.
    pub session_epoch: u64,
    tx: mpsc::UnboundedSender<Msg>,
    _rx: Task<()>,
}

/// "addr" or "addr:port" -> (addr, port).
pub fn parse_target(s: &str) -> Option<(String, u16)> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    if let Some((h, p)) = s.rsplit_once(':') {
        if !h.contains(':') {
            if let Ok(p) = p.parse::<u16>() {
                return Some((h.to_string(), p));
            }
        }
    }
    Some((s.to_string(), DEFAULT_PORT))
}

pub fn target_string(addr: &str, port: u16) -> String {
    if port == DEFAULT_PORT {
        addr.to_string()
    } else {
        format!("{addr}:{port}")
    }
}

impl AppState {
    /// Messages from other threads and the tray, handled on the main thread.
    fn message_pump(cx: &mut Context<Self>) -> (mpsc::UnboundedSender<Msg>, Task<()>) {
        let (tx, mut rx) = mpsc::unbounded::<Msg>();
        let task = cx.spawn(async move |this, cx| {
            while let Some(m) = rx.next().await {
                if this.update(cx, |s, cx| s.handle(m, cx)).is_err() {
                    break;
                }
            }
        });
        (tx, task)
    }

    pub fn new(platform: Platform, cx: &mut Context<Self>) -> Self {
        let (tx, rx_task) = Self::message_pump(cx);
        let cfg = Config::load();
        let scanner = Scanner::spawn(DEFAULT_PORT, tx.clone());
        *scanner.saved.lock().unwrap() = cfg.hosts.iter().map(|h| (h.addr.clone(), h.port)).collect();
        AppState {
            platform,
            cfg,
            page: Page::Devices,
            found: Vec::new(),
            scanning: true,
            scanner,
            hevc: None,
            running: None,
            message: None,
            display_id: 0,
            remember: true,
            host_on: false,
            host_peer: None,
            host_error: None,
            session_epoch: 0,
            tx,
            _rx: rx_task,
        }
    }

    /// For the UI preview: a state that never touches the network.
    pub fn new_offline(platform: Platform, cfg: Config, found: Vec<Found>, cx: &mut Context<Self>) -> Self {
        let (tx, rx_task) = Self::message_pump(cx);
        let scanner = Scanner { paused: Arc::new(AtomicBool::new(true)), kick: Arc::default(), saved: Arc::default() };
        AppState {
            platform,
            cfg,
            page: Page::Devices,
            found,
            scanning: false,
            scanner,
            hevc: Some(true),
            running: None,
            message: None,
            display_id: 0,
            remember: true,
            host_on: false,
            host_peer: None,
            host_error: None,
            session_epoch: 0,
            tx,
            _rx: rx_task,
        }
    }

    pub fn sender(&self) -> mpsc::UnboundedSender<Msg> {
        self.tx.clone()
    }

    pub fn startup(&mut self, launch: Launch, cx: &mut Context<Self>) {
        let (probe, tx) = (self.platform.hevc_available.clone(), self.tx.clone());
        let _ = std::thread::Builder::new().name("hevc-probe".into()).spawn(move || {
            let _ = tx.unbounded_send(Msg::Hevc(probe()));
        });
        if self.cfg.host.enabled {
            self.host_start(cx);
        }
        if let Some(req) = launch.connect {
            self.start_session(req, true, cx);
        }
    }

    fn handle(&mut self, m: Msg, cx: &mut Context<Self>) {
        match m {
            Msg::Found(f) => self.found = f,
            Msg::Scanning(b) => self.scanning = b,
            Msg::Hevc(b) => self.hevc = Some(b),
            Msg::Wake => {
                if self.running.as_ref().is_some_and(|r| r.connected()) {
                    self.session_epoch += 1;
                }
            }
            Msg::SessionDone(end) => self.finish(end),
            Msg::HostStatus(p) => self.host_peer = p,
            Msg::Tray(c) => self.tray(c, cx),
        }
        cx.notify();
    }

    fn tray(&mut self, c: TrayCmd, cx: &mut Context<Self>) {
        match c {
            // Not inside this update: building the window reads AppState.
            TrayCmd::ShowWindow => {
                let state = cx.entity();
                cx.defer(move |cx| crate::view::open_main_window(&state, cx));
            }
            TrayCmd::ToggleHost => {
                let on = !self.host_on;
                self.set_host_enabled(on, cx);
            }
            TrayCmd::CopyHostInfo => cx.write_to_clipboard(ClipboardItem::new_string(self.host_info_text())),
            TrayCmd::Disconnect => {
                if let Some(r) = &self.running {
                    r.ctl.stop.store(true, Relaxed);
                }
                if self.host_peer.is_some() {
                    if let Some(h) = &self.platform.host {
                        h.disconnect();
                    }
                }
            }
            TrayCmd::Quit => self.quit(cx),
        }
    }

    pub fn quit(&mut self, cx: &mut Context<Self>) {
        if let Some(r) = &self.running {
            r.ctl.stop.store(true, Relaxed);
        }
        if self.host_on {
            if let Some(h) = &self.platform.host {
                h.stop();
            }
        }
        self.cfg.save();
        // After this update: quitting closes windows, whose callbacks read AppState.
        cx.defer(|cx| cx.quit());
    }

    pub fn save(&self) {
        self.cfg.save();
    }

    pub fn refresh(&mut self) {
        self.scanner.kick.store(true, Relaxed);
    }

    pub fn forget(&mut self, addr: &str, port: u16) {
        self.cfg.hosts.retain(|h| !(h.addr == addr && h.port == port));
        *self.scanner.saved.lock().unwrap() = self.cfg.hosts.iter().map(|h| (h.addr.clone(), h.port)).collect();
        self.cfg.save();
    }

    pub fn found_for(&self, addr: &str, port: u16) -> Option<&Found> {
        self.found.iter().find(|f| f.addr.to_string() == addr && f.port == port)
    }

    /// Native size of the display that would be streamed from `target`, if known.
    pub fn native_size(&self, target: Option<&(String, u16)>) -> Option<(u32, u32)> {
        let f = target.and_then(|(a, p)| self.found_for(a, *p))?;
        let d = f.displays.iter().find(|x| x.id == self.display_id).or_else(|| f.displays.iter().find(|x| x.main))?;
        Some((d.width as u32, d.height as u32))
    }

    pub fn set_message(&mut self, error: bool, text: impl Into<String>) {
        self.message = Some(Message { error, text: text.into() });
    }

    /// Connect button.
    pub fn connect(&mut self, target: &str, password: &str, cx: &mut Context<Self>) {
        if self.running.is_some() {
            return;
        }
        let Some((addr, port)) = parse_target(target) else {
            self.set_message(true, "请输入被控端的 IP 地址，或在上方选择设备");
            return;
        };
        if password.is_empty() {
            self.set_message(true, "请输入密码（被控端的「本机」页或菜单栏 / 托盘图标里可以看到）");
            return;
        }
        let native = self.native_size(Some(&(addr.clone(), port)));
        let req = SessionRequest {
            addr,
            port,
            password: password.to_string(),
            display_id: self.display_id,
            native,
            settings: self.cfg.settings.clone(),
            hevc_available: self.hevc.unwrap_or(true),
            size_override: None,
            bitrate_override: None,
        };
        let remember = self.remember;
        self.start_session(req, remember, cx);
    }

    fn start_session(&mut self, req: SessionRequest, remember: bool, cx: &mut Context<Self>) {
        let tx = self.tx.clone();
        let wake = self.tx.clone();
        let ctl = SessionCtl {
            notify: Some(Arc::new(move || {
                let _ = wake.unbounded_send(Msg::Wake);
            })),
            ..Default::default()
        };
        let (c2, run) = (ctl.clone(), self.platform.run_session.clone());
        let (addr, port, password) = (req.addr.clone(), req.port, req.password.clone());
        let spawned = std::thread::Builder::new().name("session".into()).spawn(move || {
            let end = run(req, c2);
            let _ = tx.unbounded_send(Msg::SessionDone(end));
        });
        match spawned {
            Ok(_) => {
                self.cfg.save();
                self.scanner.paused.store(true, Relaxed);
                self.message = None;
                self.running = Some(Running { ctl, addr, port, password, remember });
            }
            Err(e) => self.set_message(true, format!("无法启动会话线程：{e}")),
        }
        cx.notify();
    }

    pub fn stop_session(&mut self) {
        if let Some(r) = &self.running {
            r.ctl.stop.store(true, Relaxed);
        }
    }

    fn finish(&mut self, end: SessionEnd) {
        let Some(r) = self.running.take() else { return };
        self.cfg.settings = end.settings;
        if let Some(name) = end.host_name {
            self.cfg.remember(SavedHost {
                addr: r.addr.clone(),
                port: r.port,
                name,
                password: if r.remember { r.password.clone() } else { String::new() },
                display_id: end.display_id,
                last_used: unix_now(),
                os: end.host_os,
            });
            self.display_id = end.display_id;
            *self.scanner.saved.lock().unwrap() = self.cfg.hosts.iter().map(|h| (h.addr.clone(), h.port)).collect();
        }
        self.cfg.save();
        self.message = Some(match end.error {
            Some(e) => Message { error: true, text: e },
            None => Message { error: false, text: "会话已结束".into() },
        });
        self.session_epoch += 1;
        self.scanner.paused.store(false, Relaxed);
        self.scanner.kick.store(true, Relaxed);
    }

    // ---- this computer as a host ----

    pub fn host_supported(&self) -> bool {
        self.platform.host.is_some()
    }

    fn host(&self) -> Option<Arc<dyn HostBackend>> {
        self.platform.host.clone()
    }

    fn host_start(&mut self, cx: &mut Context<Self>) {
        let Some(h) = self.host() else { return };
        if self.cfg.host.password.is_empty() {
            self.cfg.host.password = new_password();
        }
        let tx = self.tx.clone();
        match h.start(
            self.cfg.host.port,
            &self.cfg.host.password,
            Box::new(move |s| {
                let _ = tx.unbounded_send(Msg::HostStatus(s));
            }),
        ) {
            Ok(()) => {
                self.host_on = true;
                self.host_error = None;
            }
            Err(e) => {
                self.host_on = false;
                self.host_error = Some(format!("{e:#}"));
            }
        }
        cx.notify();
    }

    pub fn set_host_enabled(&mut self, on: bool, cx: &mut Context<Self>) {
        if on == self.host_on {
            return;
        }
        if on {
            self.host_start(cx);
            self.cfg.host.enabled = self.host_on;
        } else {
            if let Some(h) = self.host() {
                h.stop();
            }
            self.host_on = false;
            self.host_peer = None;
            self.host_error = None;
            self.cfg.host.enabled = false;
        }
        self.cfg.save();
        cx.notify();
    }

    pub fn host_new_password(&mut self, cx: &mut Context<Self>) {
        self.cfg.host.password = new_password();
        if let Some(h) = self.host() {
            h.set_password(&self.cfg.host.password);
        }
        self.cfg.save();
        cx.notify();
    }

    pub fn host_disconnect(&mut self) {
        if let Some(h) = self.host() {
            h.disconnect();
        }
    }

    /// This computer's addresses with their link kind.
    pub fn local_addresses(&self) -> Vec<(String, &'static str)> {
        discovery::local_links()
            .into_iter()
            .map(|(ip, kind)| (ip.to_string(), if kind == 1 { "有线" } else if kind == 2 { "Wi-Fi" } else { "" }))
            .collect()
    }

    pub fn host_info_text(&self) -> String {
        let addrs: Vec<String> = self.local_addresses().into_iter().map(|(a, _)| a).collect();
        let port = self.cfg.host.port;
        let addr = match addrs.first() {
            Some(a) if port == DEFAULT_PORT => a.clone(),
            Some(a) => format!("{a}:{port}"),
            None => "（无网络）".into(),
        };
        format!("uulan {}  地址 {}  密码 {}", self.platform.device_name, addr, self.cfg.host.password)
    }
}
