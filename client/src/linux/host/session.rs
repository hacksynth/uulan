//! One viewer session on the Linux host: Hello/HelloAck, capture -> GStreamer encode -> paced UDP,
//! X11/Wayland input injection, cursor shapes, PulseAudio loopback and clipboard sync.

use super::capture::Capture;
use super::displays::{self, Display};
use super::encoder::{EncStats, Encoded, Encoder, Output};
use super::input::Injector;
use super::portal::PortalSession;
use super::Server;
use crate::host_net::adapt::{self, RateControl};
use crate::host_net::log;
use crate::host_net::udp::{Handlers, Udp};
use crate::linux::audio;
use crate::linux::clipboard::Clipboard;
use crate::net::{now_us, read_msg, write_msg};
use crate::proto::*;
use anyhow::{anyhow, Result};
use std::net::{IpAddr, Shutdown, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::{sync_channel, SyncSender};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

const HIDDEN_FPS: u32 = 10;

static PIPELINE_BUSY: Mutex<bool> = Mutex::new(false);
static PIPELINE_FREE: Condvar = Condvar::new();

struct PipelineGate;

impl PipelineGate {
    fn acquire(d: Duration) -> (PipelineGate, Duration) {
        let t0 = Instant::now();
        let busy = PIPELINE_BUSY.lock().unwrap();
        let (mut busy, timeout) = PIPELINE_FREE.wait_timeout_while(busy, d, |b| *b).unwrap();
        if timeout.timed_out() {
            log("previous video pipeline still closing after 3 s; starting anyway");
        }
        *busy = true;
        (PipelineGate, t0.elapsed())
    }
}

impl Drop for PipelineGate {
    fn drop(&mut self) {
        *PIPELINE_BUSY.lock().unwrap() = false;
        PIPELINE_FREE.notify_all();
    }
}

pub struct Ctl {
    pub stop: AtomicBool,
    tcp: Mutex<TcpStream>,
    keyframe: AtomicBool,
    last_keyframe_us: AtomicU64,
    pub hidden: AtomicBool,
    pub fps: AtomicU32,
    pub kbps: AtomicU32,
    ceiling_kbps: u32,
    adaptive: bool,
    viewport: Mutex<Option<(u32, u32)>>,
    viewport_changed: AtomicBool,
    pub cursor_scale: AtomicU32,
    enc_stats: Arc<EncStats>,
    cap_frames: AtomicU64,
    fail: Mutex<Option<String>>,
}

impl Ctl {
    pub fn send(&self, ty: u8, payload: &[u8]) -> bool {
        let mut s = self.tcp.lock().unwrap();
        write_msg(&mut s, ty, payload).is_ok()
    }

    pub fn request_keyframe(&self) {
        let now = now_us();
        let last = self.last_keyframe_us.load(Relaxed);
        if last != 0 && now.saturating_sub(last) < 400_000 {
            return;
        }
        self.last_keyframe_us.store(now, Relaxed);
        self.keyframe.store(true, Relaxed);
    }

    fn fail(&self, why: String) {
        *self.fail.lock().unwrap() = Some(why);
        let _ = self.tcp.lock().unwrap().shutdown(Shutdown::Both);
    }
}

pub struct Session {
    pub ctl: Arc<Ctl>,
    token: u32,
    udp: Arc<Udp>,
    input: Mutex<Option<Arc<Injector>>>,
    clipboard: Mutex<Option<Arc<Clipboard>>>,
    started: AtomicBool,
    stopped: AtomicBool,
}

impl Session {
    pub fn stop(&self, reason: &str, bye: u8) {
        if self.stopped.swap(true, Relaxed) {
            return;
        }
        self.ctl.stop.store(true, Relaxed);
        self.udp.end_session(self.token);
        if let Some(i) = self.input.lock().unwrap().take() {
            i.release_all();
        }
        if let Some(c) = self.clipboard.lock().unwrap().take() {
            c.stop();
        }
        let started = self.started.load(Relaxed);
        if bye != 0 && started {
            self.ctl.send(T_BYE, &[bye]);
        }
        let _ = self.ctl.tcp.lock().unwrap().shutdown(Shutdown::Both);
        if started {
            log(format!("session ended ({reason})"));
        }
    }
}

fn ack_error(tcp: &mut TcpStream, status: u8) {
    let _ = write_msg(tcp, T_HELLO_ACK, &[status]);
}

pub(super) fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |d, (x, y)| d | (x ^ y)) == 0
}

fn fit(native: (u32, u32), req: (u32, u32)) -> (u32, u32) {
    let (pw, ph) = (native.0.max(2) as f64, native.1.max(2) as f64);
    let (w, h) = if req.0 > 0 && req.1 > 0 {
        let s = (req.0 as f64 / pw).min(req.1 as f64 / ph).min(1.0);
        ((pw * s) as u32, (ph * s) as u32)
    } else {
        (native.0, native.1)
    };
    (w.max(2) & !1, h.max(2) & !1)
}

fn window_size(native: (u32, u32), base: (u32, u32), viewport: Option<(u32, u32)>) -> (u32, u32) {
    let (pw, ph) = (native.0.max(2) as f64, native.1.max(2) as f64);
    let mut s = base.0 as f64 / pw;
    if let Some((vw, vh)) = viewport.filter(|v| v.0 > 0 && v.1 > 0) {
        s = s.min(vw as f64 / pw).min(vh as f64 / ph);
    }
    s = s.max(640.0 / pw);
    let w = ((pw * s).floor() as u32) & !1;
    let h = ((w as f64 * ph / pw).floor() as u32) & !1;
    (w.min(base.0), h.min(base.1))
}

fn effective_kbps(kbps: u32, base: (u32, u32), cur: (u32, u32)) -> u32 {
    let ratio = (cur.0 as f64 * cur.1 as f64) / (base.0 as f64 * base.1 as f64).max(1.0);
    ((kbps as f64 * ratio.sqrt().clamp(0.5, 1.0)) as u32).max(2_000)
}

pub fn run(server: Arc<Server>, stream: TcpStream) {
    let peer = match stream.peer_addr() {
        Ok(a) => a,
        Err(_) => return,
    };
    let IpAddr::V4(ip) = peer.ip() else { return };
    let _ = stream.set_nodelay(true);
    log(format!("TCP connection from {peer}"));
    let mut rd = match stream.try_clone() {
        Ok(s) => s,
        Err(_) => return,
    };
    let _ = rd.set_read_timeout(Some(Duration::from_secs(10)));
    let Ok((T_HELLO, body)) = read_msg(&mut rd) else { return };
    let _ = rd.set_read_timeout(None);
    let mut r = Reader::new(&body);
    let Some(version) = r.u16() else { return };
    if version != VERSION {
        log(format!("client protocol v{version}, host v{VERSION}: rejected"));
        return ack_error(&mut rd, 2);
    }
    let (Some(req_w), Some(req_h), Some(req_fps), Some(req_kbps), Some(codec), Some(flags), Some(display_id), Some(pw_len)) =
        (r.u16(), r.u16(), r.u16(), r.u32(), r.u8(), r.u8(), r.u32(), r.u16())
    else {
        return;
    };
    let Some(pw) = r.bytes(pw_len as usize) else { return };
    let hello_viewport = match (r.u16(), r.u16()) {
        (Some(w), Some(h)) if w > 0 && h > 0 => Some((w as u32, h as u32)),
        _ => None,
    };
    if !server.password_matches(pw) {
        log(format!("wrong password from {ip}"));
        return ack_error(&mut rd, 1);
    }

    let fps = (req_fps as u32).clamp(10, server.opts.max_fps);
    let kbps = req_kbps.clamp(2_000, server.opts.max_kbps);
    let wayland = displays::is_wayland_session();
    let portal = if wayland {
        match server.ensure_portal() {
            Ok(p) => Some(p),
            Err(e) => {
                log(format!("Wayland portal unavailable ({e:#}); refusing blank XWayland fallback"));
                return ack_error(&mut rd, 3);
            }
        }
    } else {
        None
    };

    let mut granted = flags & (F_AUDIO | F_CLIPBOARD | F_TELEMETRY);
    if portal.is_some() {
        // Wayland ScreenCast embeds the cursor in the video stream.
        granted |= F_CURSOR_IN_VIDEO;
    }
    let telemetry = granted & F_TELEMETRY != 0;
    let all = displays::all();
    let Some(display) = displays::choose(&all, display_id) else {
        log("no display to capture");
        return ack_error(&mut rd, 3);
    };

    let token = {
        use std::hash::{BuildHasher, Hasher};
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u64(now_us());
        (h.finish() as u32).max(1)
    };
    let ctl = Arc::new(Ctl {
        stop: AtomicBool::new(false),
        tcp: Mutex::new(stream),
        keyframe: AtomicBool::new(false),
        last_keyframe_us: AtomicU64::new(0),
        hidden: AtomicBool::new(false),
        fps: AtomicU32::new(fps),
        kbps: AtomicU32::new(if telemetry { kbps.min(adapt::START_KBPS) } else { kbps }),
        ceiling_kbps: kbps,
        adaptive: telemetry,
        viewport: Mutex::new(hello_viewport),
        viewport_changed: AtomicBool::new(false),
        cursor_scale: AtomicU32::new(1f32.to_bits()),
        enc_stats: Arc::new(EncStats::default()),
        cap_frames: AtomicU64::new(0),
        fail: Mutex::new(None),
    });
    let session = Arc::new(Session {
        ctl: ctl.clone(),
        token,
        udp: server.udp.clone(),
        input: Mutex::new(None),
        clipboard: Mutex::new(None),
        started: AtomicBool::new(false),
        stopped: AtomicBool::new(false),
    });
    server.activate(&session);

    let inj = Arc::new(Injector::new(display.rect.clone(), portal.clone()));
    *session.input.lock().unwrap() = Some(inj.clone());
    {
        let (i1, i2, c) = (inj.clone(), inj.clone(), ctl.clone());
        server.udp.begin_session(
            token,
            ip,
            telemetry,
            Handlers {
                mouse_move: Box::new(move |x, y| i1.mouse_move(x, y)),
                mouse_rel: Box::new(move |dx, dy| i2.mouse_rel(dx, dy)),
                ready: Box::new(move || c.request_keyframe()),
            },
        );
    }

    let (tx, rx) = sync_channel(1);
    {
        let (ctl, udp, display, portal) = (ctl.clone(), server.udp.clone(), display.clone(), portal.clone());
        let req = (req_w as u32, req_h as u32);
        let _ = std::thread::Builder::new()
            .name("linux-host-video".into())
            .spawn(move || video_main(ctl, udp, display, portal, req, codec == 1, token, tx));
    }
    let init = rx.recv().unwrap_or_else(|_| Err(anyhow!("video thread died")));
    let init = match init {
        Ok(i) => i,
        Err(e) => {
            log(format!("failed to start: {e:#}"));
            if wayland {
                // The cached portal session may have been revoked/closed on the desktop.
                server.clear_portal();
            }
            ack_error(&mut rd, 3);
            session.stop("start failed", 0);
            server.finished(&session);
            return;
        }
    };

    let mut w = Writer::with_capacity(256);
    w.u8(0)
        .u32(token)
        .u16(server.udp.port)
        .u16(init.size.0 as u16)
        .u16(init.size.1 as u16)
        .u16(fps as u16)
        .u32(kbps)
        .u8(init.hevc as u8)
        .u8(granted)
        .u32(display.id);
    write_displays(&mut w, &displays::infos(&all));
    w.str8(&server.name).u8(OS_LINUX);
    ctl.send(T_HELLO_ACK, &w.0);
    if telemetry {
        let mut t = Writer::with_capacity(12);
        t.u8(STREAM_TARGETS_SCHEMA).u8(0).u16(fps as u16).u32(ctl.kbps.load(Relaxed)).u32(1);
        ctl.send(T_STREAM_TARGETS, &t.0);
    }
    session.started.store(true, Relaxed);
    log(format!(
        "session started for {ip}: {} {}x{}@{fps} {kbps} kbps {} via {} ({}) audio={} clipboard={}",
        display.name,
        init.size.0,
        init.size.1,
        if init.hevc { "HEVC" } else { "H.264" },
        init.encoder,
        init.backend,
        granted & F_AUDIO != 0,
        granted & F_CLIPBOARD != 0
    ));
    server.status(Some(format!("{ip} · {}×{} · {}", init.size.0, init.size.1, display.name)));

    if granted & F_CURSOR_IN_VIDEO == 0 {
        let c = ctl.clone();
        let _ = std::thread::Builder::new().name("linux-host-cursor".into()).spawn(move || {
            super::cursor::run(&c.stop, &c.cursor_scale, |t, p| {
                c.send(t, &p);
            })
        });
    }
    if granted & F_AUDIO != 0 {
        let (c, udp) = (ctl.clone(), server.udp.clone());
        let _ = std::thread::Builder::new().name("linux-host-audio".into()).spawn(move || {
            audio::capture_loop(&c.stop, |pcm, us| udp.send_audio(pcm, 2, 48_000, us, token))
        });
    }
    if granted & F_CLIPBOARD != 0 {
        let c = ctl.clone();
        let cb = Clipboard::start(move |text| {
            let mut w = Writer::with_capacity(text.len() + 1);
            w.u8(0).bytes(text.as_bytes());
            c.send(T_CLIPBOARD, &w.0);
        });
        *session.clipboard.lock().unwrap() = Some(cb);
    }

    while let Ok((ty, body)) = read_msg(&mut rd) {
        dispatch(&session, &inj, ty, &body);
    }
    let reason = ctl.fail.lock().unwrap().take().unwrap_or_else(|| "connection closed".into());
    session.stop(&reason, 0);
    server.finished(&session);
}

fn dispatch(s: &Session, inj: &Injector, ty: u8, body: &[u8]) {
    let mut r = Reader::new(body);
    match ty {
        T_KEY => {
            if let (Some(sc), Some(f)) = (r.u16(), r.u8()) {
                inj.key(sc, f & 1 != 0);
            }
        }
        T_MOUSE_BUTTON => {
            if let (Some(b), Some(f), Some(x), Some(y)) = (r.u8(), r.u8(), r.u16(), r.u16()) {
                inj.button(b, f & 1 != 0, x, y, f & 2 != 0);
            }
        }
        T_SCROLL => {
            if let (Some(dx), Some(dy)) = (r.u16(), r.u16()) {
                inj.scroll(dx as i16, dy as i16);
            }
        }
        T_REQUEST_KEYFRAME => s.ctl.request_keyframe(),
        T_VIEWPORT => {
            if let (Some(w), Some(h)) = (r.u16(), r.u16()) {
                *s.ctl.viewport.lock().unwrap() = Some((w as u32, h as u32));
                s.ctl.viewport_changed.store(true, Relaxed);
            }
        }
        T_VISIBILITY => {
            if let Some(v) = r.u8() {
                s.ctl.hidden.store(v == 0, Relaxed);
            }
        }
        T_RELEASE_ALL => inj.release_all(),
        T_CLIPBOARD => {
            if r.u8() == Some(0) {
                if let (Ok(text), Some(cb)) = (String::from_utf8(r.rest().to_vec()), s.clipboard.lock().unwrap().clone()) {
                    cb.apply(text);
                }
            }
        }
        _ => {}
    }
}

struct VideoInit {
    size: (u32, u32),
    hevc: bool,
    encoder: String,
    backend: &'static str,
}

#[allow(clippy::too_many_arguments)]
fn video_main(
    ctl: Arc<Ctl>,
    udp: Arc<Udp>,
    display: Display,
    portal: Option<Arc<PortalSession>>,
    req: (u32, u32),
    hevc: bool,
    token: u32,
    init_tx: SyncSender<Result<VideoInit>>,
) {
    let (_gate, waited) = PipelineGate::acquire(Duration::from_secs(3));
    if ctl.stop.load(Relaxed) {
        let _ = init_tx.send(Err(anyhow!("session replaced while waiting")));
        return;
    }
    let next_id = Arc::new(AtomicU32::new(1));
    let out: Output = {
        let udp = udp.clone();
        Arc::new(move |e: Encoded| udp.send_frame(e.data, e.key, e.capture_us, e.id, token))
    };

    let t0 = Instant::now();
    let (mut cap, native) = if let Some(p) = &portal {
        let native = (display.width().max(p.width).max(2), display.height().max(p.height).max(2));
        (None, native)
    } else {
        match Capture::new(&display, None) {
            Ok(c) => {
                let n = c.native();
                (Some(c), n)
            }
            Err(e) => {
                let _ = init_tx.send(Err(e));
                return;
            }
        }
    };
    let cap_ms = t0.elapsed().as_millis();
    let base = fit(native, req);
    let vp = *ctl.viewport.lock().unwrap();
    let size = if vp.is_some() { window_size(native, base, vp) } else { base };
    let (fps, kbps) = (ctl.fps.load(Relaxed), ctl.kbps.load(Relaxed));
    let t1 = Instant::now();
    let enc_res = if let Some(p) = &portal {
        Encoder::new_wayland_direct(
            p.clone(),
            size.0,
            size.1,
            fps,
            effective_kbps(kbps, base, size),
            hevc,
            next_id.clone(),
            out.clone(),
            ctl.enc_stats.clone(),
        )
    } else {
        Encoder::new(
            native.0,
            native.1,
            size.0,
            size.1,
            fps,
            effective_kbps(kbps, base, size),
            hevc,
            next_id.clone(),
            out.clone(),
            ctl.enc_stats.clone(),
        )
    };
    let enc = match enc_res {
        Ok(e) => e,
        Err(e) => {
            let _ = init_tx.send(Err(e));
            return;
        }
    };
    let backend = if portal.is_some() {
        if enc.zero_copy {
            "Wayland PipeWire GPU zero-copy"
        } else {
            "Wayland PipeWire direct"
        }
    } else {
        cap.as_ref().map_or("X11", |c| c.backend_name())
    };
    log(format!(
        "pipeline ready: waited {} ms, capture {} ms ({backend}), encoder {} ms ({})",
        waited.as_millis(),
        cap_ms,
        t1.elapsed().as_millis(),
        enc.name
    ));
    let _ = init_tx.send(Ok(VideoInit {
        size,
        hevc: enc.hevc,
        encoder: enc.name.clone(),
        backend,
    }));
    ctl.cursor_scale.store((size.0 as f32 / native.0.max(1) as f32).to_bits(), Relaxed);
    let mut enc = Some(enc);
    if let Err(e) = video_loop(&ctl, &udp, &mut cap, portal.as_ref(), native, &mut enc, base, size, &next_id, &out, token) {
        log(format!("video pipeline stopped: {e:#}"));
        ctl.fail(format!("video pipeline: {e}"));
    }
    drop(enc);
    drop(cap);
}

#[allow(clippy::too_many_arguments)]
fn video_loop(
    ctl: &Ctl,
    udp: &Udp,
    cap: &mut Option<Capture>,
    portal: Option<&Arc<PortalSession>>,
    native: (u32, u32),
    enc_slot: &mut Option<Encoder>,
    base: (u32, u32),
    start: (u32, u32),
    next_id: &Arc<AtomicU32>,
    out: &Output,
    token: u32,
) -> Result<()> {
    let mut cur = start;
    let mut rate = ctl.adaptive.then(|| RateControl::new(ctl.ceiling_kbps, ctl.kbps.load(Relaxed), Instant::now()));
    let mut targets_rev = 1u32;
    let mut next_due = Instant::now();
    let mut last_resize: Option<Instant> = None;
    let mut was_hidden = false;
    let mut last_log = Instant::now();
    let mut prev = [0u64; 9];

    while !ctl.stop.load(Relaxed) {
        let hevc = enc_slot.as_ref().is_some_and(|e| e.hevc);

        if ctl.viewport_changed.load(Relaxed) && last_resize.is_none_or(|t| t.elapsed() >= Duration::from_secs(1)) {
            ctl.viewport_changed.store(false, Relaxed);
            let vp = *ctl.viewport.lock().unwrap();
            let want = window_size(native, base, vp);
            let tiny = want != base && want.0.abs_diff(cur.0) < (cur.0 / 20).max(32);
            if want != cur && !tiny {
                *enc_slot = None;
                let first = next_id.load(Relaxed);
                let fps = if ctl.hidden.load(Relaxed) { HIDDEN_FPS } else { ctl.fps.load(Relaxed) };
                let kbps = effective_kbps(ctl.kbps.load(Relaxed), base, want);
                let e = if let Some(p) = portal {
                    Encoder::new_wayland_direct(
                        p.clone(),
                        want.0,
                        want.1,
                        fps,
                        kbps,
                        hevc,
                        next_id.clone(),
                        out.clone(),
                        ctl.enc_stats.clone(),
                    )?
                } else {
                    Encoder::new(
                        native.0,
                        native.1,
                        want.0,
                        want.1,
                        fps,
                        kbps,
                        hevc,
                        next_id.clone(),
                        out.clone(),
                        ctl.enc_stats.clone(),
                    )?
                };
                let mut w = Writer::with_capacity(8);
                w.u16(want.0 as u16).u16(want.1 as u16).u32(first);
                ctl.send(T_STREAM_SIZE, &w.0);
                log(format!("stream {}x{} -> {}x{} (window {:?})", cur.0, cur.1, want.0, want.1, vp));
                cur = want;
                *enc_slot = Some(e);
                was_hidden = false;
                ctl.cursor_scale.store((cur.0 as f32 / native.0.max(1) as f32).to_bits(), Relaxed);
                last_resize = Some(Instant::now());
                ctl.keyframe.store(true, Relaxed);
            }
        }

        let enc = enc_slot.as_ref().unwrap();
        let hidden = ctl.hidden.load(Relaxed);
        let fps = if hidden { HIDDEN_FPS } else { ctl.fps.load(Relaxed).max(1) };
        if hidden != was_hidden {
            let kbps = effective_kbps(ctl.kbps.load(Relaxed), base, cur);
            enc.set_rate(fps, if hidden { (kbps * HIDDEN_FPS / ctl.fps.load(Relaxed).max(1)).max(2_000) } else { kbps });
            log(if hidden { "viewer minimized: 10 fps" } else { "viewer restored" });
            was_hidden = hidden;
        }
        if let Some(rc) = rate.as_mut() {
            for rep in udp.take_telemetry(token) {
                let Some((kbps, why)) = rc.on_report(rep, udp.stats.bytes.load(Relaxed), Instant::now()) else { continue };
                let old = ctl.kbps.swap(kbps, Relaxed);
                if !hidden {
                    enc.set_rate(fps, effective_kbps(kbps, base, cur));
                }
                log(format!("bitrate {} -> {} Mbit/s: {why}", old / 1000, kbps / 1000));
                targets_rev += 1;
                let mut t = Writer::with_capacity(12);
                t.u8(STREAM_TARGETS_SCHEMA).u8(3).u16(ctl.fps.load(Relaxed) as u16).u32(kbps).u32(targets_rev);
                ctl.send(T_STREAM_TARGETS, &t.0);
            }
        }

        let force_kf = ctl.keyframe.swap(false, Relaxed);
        if force_kf {
            enc.request_keyframe();
        }

        if let Some(cap) = cap.as_mut() {
            let now = Instant::now();
            if !force_kf && now < next_due {
                let wait = (next_due - now).min(Duration::from_millis(8));
                std::thread::sleep(wait);
                continue;
            }
            let interval = Duration::from_secs_f64(1.0 / fps as f64);
            if let Some(frame) = cap.acquire(8, force_kf || !cap.has_image())? {
                if frame.width == native.0 && frame.height == native.1 {
                    ctl.cap_frames.fetch_add(1, Relaxed);
                    enc.submit(&frame.data, frame.capture_us)?;
                    next_due = Instant::now() + interval;
                }
            }
        } else {
            // Direct zero-copy Wayland PipeWire pipeline pushes frames internally.
            std::thread::sleep(Duration::from_millis(16));
        }

        if last_log.elapsed() >= Duration::from_secs(5) {
            let dt = last_log.elapsed().as_secs_f64();
            last_log = Instant::now();
            let s = &ctl.enc_stats;
            let u = &udp.stats;
            let cur_stats = [
                ctl.cap_frames.load(Relaxed),
                s.frames.load(Relaxed),
                s.encode_us_sum.load(Relaxed),
                s.keyframes.load(Relaxed),
                u.bytes.load(Relaxed),
                u.retransmits.load(Relaxed),
                u.cap_to_tx_sum_us.load(Relaxed),
                u.frames.load(Relaxed),
                u.retx_deduped.load(Relaxed),
            ];
            let d: Vec<u64> = cur_stats.iter().zip(prev.iter()).map(|(a, b)| a.wrapping_sub(*b)).collect();
            let cap_fps = if cap.is_some() { d[0] as f64 / dt } else { d[1] as f64 / dt };
            log(format!(
                "{}x{} capture {:.0} fps | encode {:.0} fps avg {:.1} ms (key {}) | capture→send {:.1} ms | send {:.1} Mbit/s, retx {} (dup {}), target {} Mbit/s",
                cur.0,
                cur.1,
                cap_fps,
                d[1] as f64 / dt,
                d[2] as f64 / d[1].max(1) as f64 / 1000.0,
                d[3],
                d[6] as f64 / d[7].max(1) as f64 / 1000.0,
                d[4] as f64 * 8.0 / dt / 1e6,
                d[5],
                d[8],
                ctl.kbps.load(Relaxed) / 1000,
            ));
            prev = cur_stats;
        }
    }
    Ok(())
}
