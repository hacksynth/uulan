//! Windows host: shares this PC's screen with a uulan viewer (Windows or Mac), speaking the
//! same protocol v2 as the Mac host (see PROTOCOL.md).
//!
//! Desktop Duplication -> D3D11 video processor (NV12) -> hardware MFT encoder -> paced UDP,
//! with SendInput for keyboard/mouse, WASAPI loopback for sound and clipboard sync.

mod adapt;
mod audio;
mod capture;
mod clipboard;
mod cursor;
mod displays;
mod encoder;
mod input;
mod session;
mod udp;

use crate::proto::*;
use anyhow::{Context, Result};
use session::Session;
use std::io::Write;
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
        HostOptions { port: DEFAULT_PORT, password: String::new(), max_fps: 240, max_kbps: 400_000 }
    }
}

static LOG: Mutex<Option<std::fs::File>> = Mutex::new(None);

pub fn log(msg: impl AsRef<str>) {
    let line = format!("[{:10.3}] {}", crate::net::now_us() as f64 / 1e6, msg.as_ref());
    eprintln!("{line}");
    if let Ok(mut g) = LOG.lock() {
        if let Some(f) = g.as_mut() {
            let _ = writeln!(f, "{line}");
        }
    }
}

fn open_log() {
    open_log_named("host.log");
}

fn open_log_named(name: &str) {
    if let Ok(dir) = std::env::var("APPDATA") {
        let dir = std::path::Path::new(&dir).join("uulan");
        let _ = std::fs::create_dir_all(&dir);
        if let Ok(f) = std::fs::File::create(dir.join(name)) {
            *LOG.lock().unwrap() = Some(f);
        }
    }
}

pub struct Server {
    pub opts: HostOptions,
    password: Mutex<String>,
    pub name: String,
    pub udp: Arc<udp::Udp>,
    /// Off: new connections are refused and discovery stays silent (sockets stay bound, so
    /// switching back on is instant).
    enabled: Arc<AtomicBool>,
    current: Mutex<Option<Arc<Session>>>,
    on_status: Mutex<Option<Box<dyn Fn(Option<String>) + Send>>>,
}

impl Server {
    /// A session whose password checked out becomes the active one; the old viewer gets Bye.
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

    /// Takes effect for the next connection.
    pub fn set_password(&self, pw: &str) {
        *self.password.lock().unwrap() = pw.to_string();
    }

    pub fn set_on_status(&self, f: Box<dyn Fn(Option<String>) + Send>) {
        *self.on_status.lock().unwrap() = Some(f);
    }

    pub fn set_enabled(&self, on: bool) {
        self.enabled.store(on, Relaxed);
        if !on {
            self.disconnect();
        }
        log(format!("host {}", if on { "enabled" } else { "disabled" }));
    }

    /// Disconnects the current viewer (from the host's UI).
    pub fn disconnect(&self) {
        let cur = self.current.lock().unwrap().clone();
        if let Some(s) = cur {
            s.stop("disconnected on the host", BYE_CLOSED_ON_HOST);
        }
    }
}

fn process_setup() {
    unsafe {
        use windows::Win32::UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
        // Physical pixels everywhere (capture, cursor, SendInput).
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        windows::Win32::Media::timeBeginPeriod(1);
    }
}

/// Starts the host (UDP, discovery, TCP accept loop) and returns once it is listening.
pub fn start(opts: HostOptions) -> Result<Arc<Server>> {
    process_setup();
    open_log();
    let udp = udp::Udp::bind(opts.port + 1)?;
    udp.start();
    let listener = TcpListener::bind(SocketAddr::from(([0, 0, 0, 0], opts.port)))
        .with_context(|| format!("TCP 端口 {} 已被占用（另一个被控端在运行？）", opts.port))?;
    let name = std::env::var("COMPUTERNAME").unwrap_or_else(|_| "Windows".into());
    let enabled = Arc::new(AtomicBool::new(true));
    let server = Arc::new(Server {
        password: Mutex::new(opts.password.clone()),
        name: name.clone(),
        udp,
        enabled: enabled.clone(),
        current: Mutex::new(None),
        on_status: Mutex::new(None),
        opts,
    });
    let port = server.opts.port;
    if let Err(e) = start_discovery(port + 2, port, name.clone(), enabled) {
        log(format!("discovery responder: {e:#}"));
    }
    let s = server.clone();
    std::thread::Builder::new().name("host-accept".into()).spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { continue };
            if !s.enabled.load(Relaxed) {
                continue; // dropped: the viewer sees the connection closed
            }
            let s = s.clone();
            let _ = std::thread::Builder::new().name("host-session".into()).spawn(move || session::run(s, stream));
        }
    })?;
    let ds = displays::all();
    log(format!(
        "uulan host \"{name}\" listening on TCP {port} / UDP {} (discovery {}), {} display(s): {}",
        port + 1,
        port + 2,
        ds.len(),
        ds.iter().map(|d| format!("{} {}×{} [{}]", d.name, d.width(), d.height(), d.adapter)).collect::<Vec<_>>().join(", ")
    ));
    Ok(server)
}

/// Command-line host: runs until the process is killed.
pub fn run(opts: HostOptions) -> Result<()> {
    let _server = start(opts)?;
    loop {
        std::thread::park();
    }
}

/// --host-switch-test [rounds] [ms]: what switching displays does to the pipeline, without a
/// viewer. Alternates between the displays; each round opens the capture and an encoder (odd
/// rounds a second, smaller one, like a window-sized stream), keeps the encoder busy for `ms`
/// and closes everything, logging the times to %APPDATA%\uulan\switch-test.log (not
/// host.log: a running host is writing that one).
pub fn switch_test(rounds: u32, ms: u64) {
    use std::sync::atomic::{AtomicU32, AtomicU64};
    use std::time::{Duration, Instant};
    process_setup();
    open_log_named("switch-test.log");
    let _com = crate::win::ComGuard::init();
    let _mf = crate::win::MfGuard::startup();
    let ds = displays::all();
    if ds.is_empty() {
        return log("no displays");
    }
    let out_frames = Arc::new(AtomicU64::new(0));
    let round = |i: u32| -> Result<()> {
        let d = &ds[i as usize % ds.len()];
        let t0 = Instant::now();
        let mut cap = capture::Capture::new(d)?;
        let cap_ms = t0.elapsed().as_millis();
        let mut sizes = vec![cap.native];
        if i % 2 == 1 {
            sizes.push(((cap.native.0 * 4 / 5) & !1, (cap.native.1 * 4 / 5) & !1));
        }
        for size in sizes {
            let n = out_frames.clone();
            let out: encoder::Output = Arc::new(move |_e| {
                n.fetch_add(1, Relaxed);
            });
            let before = out_frames.load(Relaxed);
            let t1 = Instant::now();
            let enc = encoder::Encoder::new(
                &cap.device,
                cap.vendor,
                size.0,
                size.1,
                144,
                50_000,
                true,
                Arc::new(AtomicU32::new(1)),
                out,
                Arc::new(encoder::EncStats::default()),
            )?;
            let enc_ms = t1.elapsed().as_millis();
            let end = Instant::now() + Duration::from_millis(ms);
            let mut submitted = 0u32;
            while Instant::now() < end {
                let fresh = cap.acquire(4)?;
                // A still screen gives no new images: re-send the last one, so frames are always
                // in flight when the encoder is closed (the case that crashed).
                let t = fresh.or_else(|| cap.has_image().then(crate::net::now_us));
                if let Some(t) = t {
                    if enc.wait_ready(Duration::from_millis(4)) {
                        let tex = cap.convert(size.0, size.1)?;
                        enc.submit(&tex, t)?;
                        submitted += 1;
                    }
                }
            }
            let t2 = Instant::now();
            drop(enc);
            log(format!(
                "round {i}: {} {}x{}: capture {cap_ms} ms ({}), encoder {enc_ms} ms, {submitted} in / {} out, close {} ms",
                d.name,
                size.0,
                size.1,
                cap.setup,
                out_frames.load(Relaxed) - before,
                t2.elapsed().as_millis()
            ));
        }
        let t3 = Instant::now();
        drop(cap);
        let ms = t3.elapsed().as_millis();
        if ms > 20 {
            log(format!("round {i}: capture closed in {ms} ms"));
        }
        Ok(())
    };
    let t = Instant::now();
    for i in 0..rounds {
        if let Err(e) = round(i) {
            log(format!("round {i} FAILED: {e:#}"));
        }
    }
    log(format!("done: {rounds} rounds in {:.1} s", t.elapsed().as_secs_f64()));
}

/// --host-probe: what this PC can capture and encode.
pub fn probe() {
    process_setup();
    open_log();
    let _com = crate::win::ComGuard::init();
    let _mf = crate::win::MfGuard::startup();
    for d in displays::all() {
        log(format!(
            "display {} \"{}\" {} {}×{} at ({},{}){} on {} (vendor {:04X})",
            d.id,
            d.name,
            d.device,
            d.width(),
            d.height(),
            d.rect.left,
            d.rect.top,
            if d.main { " main" } else { "" },
            d.adapter,
            d.vendor
        ));
        match capture::Capture::new(&d) {
            Ok(c) => log(format!("    capture ok on {} native {}×{}", c.adapter, c.native.0, c.native.1)),
            Err(e) => log(format!("    capture FAILED: {e:#}")),
        }
    }
    for e in encoder::describe() {
        log(format!("encoder {e}"));
    }
}

fn start_discovery(port: u16, tcp_port: u16, name: String, enabled: Arc<AtomicBool>) -> Result<()> {
    let s = socket2::Socket::new(socket2::Domain::IPV4, socket2::Type::DGRAM, Some(socket2::Protocol::UDP))?;
    let _ = s.set_reuse_address(true);
    s.bind(&SocketAddr::from(([0, 0, 0, 0], port)).into())?;
    let sock: std::net::UdpSocket = s.into();
    std::thread::Builder::new().name("host-discovery".into()).spawn(move || {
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
            // Trailer: this PC's IPv4 addresses and link kind (1 wired, 2 Wi-Fi), then the OS.
            let links: Vec<_> = crate::discovery::local_links().into_iter().take(16).collect();
            w.u8(links.len() as u8);
            for (ip, kind) in links {
                w.bytes(&ip.octets()).u8(kind);
            }
            w.u8(OS_WINDOWS);
            let _ = sock.send_to(&w.0, from);
        }
    })?;
    Ok(())
}
