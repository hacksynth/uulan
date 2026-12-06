//! Linux host: shares this Linux desktop with any uulan viewer (Windows, macOS, Linux)
//! speaking protocol v2 (PROTOCOL.md).
//!
//! Supports both X11 (MIT-SHM + RandR + XTest + XFixes) and Wayland
//! (xdg-desktop-portal RemoteDesktop/ScreenCast + PipeWire), with hardware-first
//! GStreamer H.264/HEVC encoding, PulseAudio/PipeWire loopback audio and clipboard sync.

mod capture;
mod cursor;
pub mod displays;
mod encoder;
mod input;
mod portal;
mod session;

use crate::host_net::{log, open_log_named, udp};
use crate::proto::*;
use anyhow::{Context, Result};
use portal::PortalSession;
use session::Session;
use std::net::{SocketAddr, TcpListener};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex};

pub struct HostOptions {
    pub port: u16,
    pub password: String,
    pub max_fps: u32,
    pub max_kbps: u32,
}

impl Default for HostOptions {
    fn default() -> Self {
        HostOptions { port: DEFAULT_PORT, password: String::new(), max_fps: 144, max_kbps: 400_000 }
    }
}

pub fn device_name() -> String {
    if let Ok(h) = std::fs::read_to_string("/etc/hostname") {
        let s = h.trim();
        if !s.is_empty() {
            return s.to_string();
        }
    }
    std::env::var("HOSTNAME")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Linux".into())
}

pub struct Server {
    pub opts: HostOptions,
    password: Mutex<String>,
    pub name: String,
    pub udp: Arc<udp::Udp>,
    enabled: Arc<AtomicBool>,
    current: Mutex<Option<Arc<Session>>>,
    on_status: Mutex<Option<Box<dyn Fn(Option<String>) + Send>>>,
    portal: Mutex<Option<Arc<PortalSession>>>,
    portal_lock: Mutex<()>,
}

impl Server {
    /// Returns the cached Wayland portal session, or opens one (serialized so reconnects
    /// never spawn overlapping permission dialogs).
    pub fn ensure_portal(&self) -> Result<Arc<PortalSession>> {
        let _guard = self.portal_lock.lock().unwrap();
        if let Some(p) = self.portal.lock().unwrap().as_ref() {
            return Ok(p.clone());
        }
        let p = Arc::new(PortalSession::open()?);
        *self.portal.lock().unwrap() = Some(p.clone());
        Ok(p)
    }

    pub fn clear_portal(&self) {
        *self.portal.lock().unwrap() = None;
    }

    pub fn prewarm_portal(self: &Arc<Self>) {
        if !displays::is_wayland_session() {
            return;
        }
        let s = self.clone();
        let _ = std::thread::Builder::new().name("linux-portal-prewarm".into()).spawn(move || {
            if let Err(e) = s.ensure_portal() {
                log(format!("portal prewarm: {e:#}"));
            }
        });
    }
    fn activate(&self, s: &Arc<Session>) {
        let old = self.current.lock().unwrap().replace(s.clone());
        if let Some(old) = old.filter(|o| !Arc::ptr_eq(o, s)) {
            old.stop("replaced by a new connection", BYE_REPLACED);
        }
    }

    fn finished(&self, s: &Arc<Session>) {
        let mut cur = self.current.lock().unwrap();
        if cur.as_ref().is_some_and(|c| Arc::ptr_eq(c, s)) {
            *cur = None;
            drop(cur);
            self.status(None);
        }
    }

    fn status(&self, s: Option<String>) {
        if let Some(f) = self.on_status.lock().unwrap().as_ref() {
            f(s);
        }
    }

    pub fn password_matches(&self, pw: &[u8]) -> bool {
        session::constant_time_eq(pw, self.password.lock().unwrap().as_bytes())
    }

    pub fn set_password(&self, pw: &str) {
        *self.password.lock().unwrap() = pw.to_string();
    }

    pub fn set_on_status(&self, f: Box<dyn Fn(Option<String>) + Send>) {
        *self.on_status.lock().unwrap() = Some(f);
    }

    pub fn set_enabled(self: &Arc<Self>, on: bool) {
        let was = self.enabled.swap(on, Relaxed);
        if on {
            if !was {
                self.prewarm_portal();
            }
        } else {
            self.disconnect();
            self.clear_portal();
        }
        log(format!("host {}", if on { "enabled" } else { "disabled" }));
    }

    pub fn disconnect(&self) {
        let cur = self.current.lock().unwrap().clone();
        if let Some(s) = cur {
            s.stop("disconnected on the host", BYE_CLOSED_ON_HOST);
        }
    }
}

pub fn start(opts: HostOptions) -> Result<Arc<Server>> {
    open_log_named("host.log");
    let udp = udp::Udp::bind(opts.port + 1)?;
    udp.start();
    let listener = TcpListener::bind(SocketAddr::from(([0, 0, 0, 0], opts.port)))
        .with_context(|| format!("TCP 端口 {} 已被占用（另一个被控端在运行？）", opts.port))?;
    let name = device_name();
    let enabled = Arc::new(AtomicBool::new(true));
    let server = Arc::new(Server {
        password: Mutex::new(opts.password.clone()),
        name: name.clone(),
        udp,
        enabled: enabled.clone(),
        current: Mutex::new(None),
        on_status: Mutex::new(None),
        portal: Mutex::new(None),
        portal_lock: Mutex::new(()),
        opts,
    });
    server.prewarm_portal();
    let port = server.opts.port;
    if let Err(e) = start_discovery(port + 2, port, name.clone(), enabled) {
        log(format!("discovery responder: {e:#}"));
    }
    let s = server.clone();
    std::thread::Builder::new().name("linux-host-accept".into()).spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { continue };
            if !s.enabled.load(Relaxed) {
                continue;
            }
            let s = s.clone();
            let _ = std::thread::Builder::new().name("linux-host-session".into()).spawn(move || session::run(s, stream));
        }
    })?;
    let ds = displays::all();
    log(format!(
        "uulan Linux host \"{name}\" listening on TCP {port} / UDP {} (discovery {}), session={}, {} display(s): {}",
        port + 1,
        port + 2,
        if displays::is_wayland_session() { "wayland" } else { "x11" },
        ds.len(),
        ds.iter().map(|d| format!("{} {}×{} [{}]", d.name, d.width(), d.height(), d.backend)).collect::<Vec<_>>().join(", ")
    ));
    Ok(server)
}

pub fn run(opts: HostOptions) -> Result<()> {
    let _server = start(opts)?;
    loop {
        std::thread::park();
    }
}

pub fn probe() {
    open_log_named("host.log");
    log(format!(
        "Linux session type: {} (DISPLAY={:?}, WAYLAND_DISPLAY={:?})",
        if displays::is_wayland_session() { "Wayland" } else { "X11" },
        std::env::var_os("DISPLAY"),
        std::env::var_os("WAYLAND_DISPLAY")
    ));
    for d in displays::all() {
        log(format!(
            "display {} \"{}\" {}×{} at ({},{}){} [{}]",
            d.id,
            d.name,
            d.width(),
            d.height(),
            d.rect.left,
            d.rect.top,
            if d.main { " main" } else { "" },
            d.backend
        ));
    }
    for line in crate::linux::gst::describe_codecs() {
        log(line);
    }
}

fn start_discovery(port: u16, tcp_port: u16, name: String, enabled: Arc<AtomicBool>) -> Result<()> {
    let s = socket2::Socket::new(socket2::Domain::IPV4, socket2::Type::DGRAM, Some(socket2::Protocol::UDP))?;
    let _ = s.set_reuse_address(true);
    s.bind(&SocketAddr::from(([0, 0, 0, 0], port)).into())?;
    let sock: std::net::UdpSocket = s.into();
    std::thread::Builder::new().name("linux-host-disc".into()).spawn(move || {
        let mut buf = [0u8; 512];
        loop {
            let Ok((n, from)) = sock.recv_from(&mut buf) else { continue };
            let mut r = Reader::new(&buf[..n]);
            if r.u16() != Some(MAGIC) || r.u8() != Some(D_REQUEST) || !enabled.load(Relaxed) {
                continue;
            }
            let mut w = Writer::with_capacity(256);
            w.udp_header(D_REPLY, 0, 0).u16(VERSION).u16(tcp_port).str8(&name);
            write_displays(&mut w, &displays::infos(&displays::all()));
            let links: Vec<_> = crate::discovery::local_links().into_iter().take(16).collect();
            w.u8(links.len() as u8);
            for (ip, kind) in links {
                w.bytes(&ip.octets()).u8(kind);
            }
            w.u8(OS_LINUX);
            let _ = sock.send_to(&w.0, from);
        }
    })?;
    Ok(())
}

/// HostBackend implementation wired into the shared GPUI main window's "允许被控" switch.
#[derive(Default)]
pub struct LinuxHost {
    server: Mutex<Option<Arc<Server>>>,
}

impl uulan_ui::HostBackend for LinuxHost {
    fn start(&self, port: u16, password: &str, on_status: Box<dyn Fn(Option<String>) + Send + Sync>) -> Result<()> {
        let mut g = self.server.lock().unwrap();
        let server = match g.as_ref() {
            Some(s) => s.clone(),
            None => {
                let s = start(HostOptions { port, password: password.to_string(), ..Default::default() })?;
                *g = Some(s.clone());
                s
            }
        };
        server.set_password(password);
        server.set_on_status(on_status);
        server.set_enabled(true);
        Ok(())
    }

    fn stop(&self) {
        if let Some(s) = self.server.lock().unwrap().as_ref() {
            s.set_enabled(false);
        }
    }

    fn disconnect(&self) {
        if let Some(s) = self.server.lock().unwrap().as_ref() {
            s.disconnect();
        }
    }

    fn set_password(&self, password: &str) {
        if let Some(s) = self.server.lock().unwrap().as_ref() {
            s.set_password(password);
        }
    }
}
