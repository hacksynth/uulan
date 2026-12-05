//! Receive-only viewer: verifies the transport and measures host→client latency.
//! Used with --headless, and as the session behind the launcher on non-Windows systems.

use crate::net::{now_us, Client, Event};
use crate::session::SessionCtl;
#[cfg(not(windows))]
use crate::session::{SessionEnd, SessionRequest};
use anyhow::Result;
use std::io::Write;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::mpsc::RecvTimeoutError;
use std::time::{Duration, Instant};

pub struct HeadlessOptions {
    pub dump: Option<String>,
    pub seconds: Option<u64>,
}

/// Returns Some(reason) if the host went away.
fn receive(client: &Client, o: &HeadlessOptions, ctl: Option<&SessionCtl>) -> Result<Option<String>> {
    let mut dump = match &o.dump {
        Some(p) => Some(std::io::BufWriter::new(std::fs::File::create(p)?)),
        None => None,
    };
    let start = Instant::now();
    let mut last_print = Instant::now();
    let started = Instant::now();
    let mut viewport_sent = false;
    let mut total_frames = 0u64;
    let mut keyframes = 0u64;
    let mut audio_last = 0u64;
    let mut ended = None;
    loop {
        if o.seconds.is_some_and(|s| start.elapsed() >= Duration::from_secs(s)) {
            break;
        }
        if ctl.is_some_and(|c| c.stop.load(Relaxed)) {
            break;
        }
        while let Ok(ev) = client.events.try_recv() {
            match ev {
                Event::Disconnected(why) => ended = Some(why),
                Event::CursorShape { id, w, h, hot_x, hot_y, .. } => {
                    if ctl.is_none() {
                        eprintln!("cursor shape {id:08x} {w}x{h} hot=({hot_x},{hot_y})")
                    }
                }
                Event::CursorSet(_) => {}
                Event::Bye(code) => {
                    ended = Some(crate::session::bye_message(code).to_string());
                }
                Event::Clipboard(text) => {
                    let preview: String = text.chars().take(40).collect();
                    eprintln!("clipboard from host: {} chars: {preview:?}", text.chars().count());
                }
                Event::StreamTargets { reason, fps, kbps, revision } => {
                    if ctl.is_none() {
                        eprintln!("stream targets rev={revision} reason={reason} fps={fps} kbps={kbps}");
                    }
                }
            }
        }
        if ended.is_some() {
            break;
        }
        // Test hook: UULAN_TEST_VIEWPORT=WxH reports that viewport 3 s in (exercises stream re-sizing).
        if !viewport_sent && started.elapsed() >= Duration::from_secs(3) {
            viewport_sent = true;
            if let Some((w, h)) = std::env::var("UULAN_TEST_VIEWPORT").ok().and_then(|v| {
                let (a, b) = v.split_once('x')?;
                Some((a.parse().ok()?, b.parse().ok()?))
            }) {
                eprintln!("sending viewport {w}x{h}");
                client.input.viewport(w, h);
            }
        }
        match client.frames.recv_timeout(Duration::from_millis(50)) {
            Ok(f) => {
                let ps = client.stats.pending_size.load(Relaxed);
                if ps != 0 && f.key && (f.id.wrapping_sub(ps as u32) as i32) >= 0 {
                    eprintln!("stream now {}x{} from keyframe {}", ps >> 48, (ps >> 32) & 0xFFFF, f.id);
                    client.stats.pending_size.store(0, Relaxed);
                }
                total_frames += 1;
                keyframes += f.key as u64;
                if let Some(c) = f.capture_us {
                    client.stats.record_end_to_end(now_us().saturating_sub(c));
                }
                client.stats.record_rendered();
                if let Some(d) = dump.as_mut() {
                    d.write_all(&f.data)?;
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => {
                // Video stopped: the control channel tells us why (bye / closed).
                while ended.is_none() {
                    match client.events.recv_timeout(Duration::from_millis(500)) {
                        Ok(Event::Bye(code)) => ended = Some(crate::session::bye_message(code).to_string()),
                        Ok(Event::Disconnected(why)) => ended = Some(why),
                        Ok(_) => {}
                        Err(_) => break,
                    }
                }
                break;
            }
        }
        // Drain audio like a player would (keeps the queue bounded and counts packets).
        let mut sink = [0i16; 960];
        while client.audio.queued_ms() > 20 {
            client.audio.pop(&mut sink, 0);
        }
        if last_print.elapsed() >= Duration::from_secs(1) {
            let dt = last_print.elapsed().as_secs_f64();
            last_print = Instant::now();
            let s = client.stats.take();
            let ap = client.audio.packets.load(Relaxed);
            let line = format!(
                "{:5.1} fps  {:6.1} Mbit/s  采集→收齐 {:5.2} ms (max {:5.2})  rtt {:4.2} ms  重传 {} 丢帧 {} 关键帧请求 {}  音频包 {}/s 丢 {}",
                s.frames as f64 / dt,
                s.bytes as f64 * 8.0 / dt / 1e6,
                s.net_avg_ms,
                s.latency_max_ms,
                s.rtt_ms,
                s.nacks,
                s.dropped,
                s.keyframe_requests,
                ap - audio_last,
                client.audio.lost.load(Relaxed),
            );
            audio_last = ap;
            match ctl {
                Some(c) => {
                    *c.status.lock().unwrap() = line;
                    c.notify();
                }
                None => eprintln!("{line}"),
            }
        }
    }
    if let Some(d) = dump.as_mut() {
        d.flush()?;
    }
    if ctl.is_none() {
        eprintln!("received {total_frames} frames ({keyframes} keyframes)");
    }
    Ok(ended)
}

pub fn run(client: Client, o: &HeadlessOptions) -> Result<()> {
    if let Some(why) = receive(&client, o, None)? {
        eprintln!("{why}");
    }
    Ok(())
}

/// Launcher session on systems without the Windows viewer: receive and report stats.
#[cfg(not(windows))]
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
    let client = match crate::net::connect(&req.addr, req.port, &req.params(false)) {
        Ok(c) => c,
        Err(e) => {
            end.error = Some(format!("{e:#}"));
            return end;
        }
    };
    client.signal_video_ready();
    end.host_name = Some(client.info.host_name.clone());
    end.displays = client.info.displays.clone();
    end.host_os = Some(client.info.host_os);
    end.display_id = client.info.display_id;
    let i = &client.info;
    *ctl.status.lock().unwrap() = format!(
        "已连接 {}：{}×{} @{} {} {:.0} Mbit/s（此平台只接收不显示）",
        i.host_name,
        i.width,
        i.height,
        i.fps,
        if i.hevc { "HEVC" } else { "H.264" },
        i.bitrate_kbps as f64 / 1000.0
    );
    ctl.connected.store(true, Relaxed);
    ctl.notify();
    match receive(&client, &HeadlessOptions { dump: None, seconds: None }, Some(&ctl)) {
        Ok(Some(why)) => end.error = Some(format!("连接已断开：{why}")),
        Ok(None) => {}
        Err(e) => end.error = Some(format!("{e:#}")),
    }
    end
}
