//! uulan for Windows, macOS and Linux: the shared GPUI main window (devices, this computer,
//! settings), and per platform the viewer window and the host (Windows: D3D11 viewer and the
//! Rust host in win/ and host/; macOS: the Swift host and viewer in ../host, see mac/;
//! Linux: X11/Wayland host and viewer in linux/).
//!
//! Without arguments it opens the main window. With a host argument it opens the main window
//! and connects right away; with --headless it only receives and measures.

#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
#![cfg_attr(not(windows), allow(dead_code))]

#[cfg(windows)]
mod host;
#[cfg(windows)]
mod host_backend;
#[cfg(any(windows, target_os = "linux"))]
mod host_net;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod mac;
#[cfg(windows)]
mod win;

use uulan_core::{config, discovery, headless, net, proto, session};
#[cfg(target_os = "linux")]
use uulan_core::session_ui;

use anyhow::{bail, Context, Result};
use config::{CodecPref, Config, Resolution};
use session::{SessionCtl, SessionRequest};
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
use session::SessionEnd;
#[cfg(windows)]
use std::sync::Arc;

const USAGE: &str = "\
usage: uulan                      open the main window
       uulan --background         start in the tray / menu bar only
       uulan <host-ip> [options]  open it and connect right away

  --port N            control port on the host (default 47800; UDP uses N+1)
  --password PW       host password (default: the one saved by the launcher)
  --res R             native | 4k | 1944p | 1800p | 2k | 1080p | 720p  (default: launcher setting)
  --width W --height H
                      exact stream size (the host keeps the aspect ratio, never upscales)
  --fps N             frame rate cap
  --bitrate KBPS      video bitrate (default: from the quality preset)
  --codec auto|h264|hevc
  --display ID        host display id (default: main display)
  --no-audio          don't stream the Mac's sound
  --no-clipboard      don't sync the clipboard
  --cursor-in-video   draw the Mac cursor into the video instead of locally
  --no-swap-ctrl-cmd  send Ctrl as Control (default: Ctrl<->Win swapped so
                      Ctrl+C/V on Windows is Cmd+C/V on the Mac)
  --fullscreen        start in borderless fullscreen
  --vsync             wait for vblank when presenting
  --headless          receive and print stats only (no window)
  --dump FILE         with --headless: write the elementary stream to FILE
  --seconds N         with --headless: exit after N seconds
  --discover          list uulan hosts on the LAN and exit

       uulan --host --password PW [--port N]
                      share this computer's screen (Windows / Linux host)
       uulan --host-probe
                      list displays and hardware encoders, then exit
       uulan --decode-test FILE.h265 [--drop N,N...]
                      decode an HEVC file with Media Foundation and with the built-in
                      D3D11VA decoder, compare the pictures and the decode times

hotkeys in the viewer (Windows / Linux): Ctrl+Alt+Shift + F fullscreen, G game mode,
  O menu, T toolbar, S stats, M minimize, Q disconnect
";

struct Cli {
    req: SessionRequest,
    headless: bool,
    dump: Option<String>,
    seconds: Option<u64>,
}

fn parse_args(args: Vec<String>) -> Result<Option<Cli>> {
    let cfg = Config::load();
    let mut s = cfg.settings.clone();
    let mut it = args.into_iter();
    let mut host: Option<String> = None;
    let mut port = proto::DEFAULT_PORT;
    let mut password = None;
    let mut display = None;
    let (mut w, mut h) = (None, None);
    let mut bitrate = None;
    let mut headless = !cfg!(any(windows, target_os = "macos", target_os = "linux"));
    let mut dump = None;
    let mut seconds = None;
    while let Some(a) = it.next() {
        let mut val = |name: &str| it.next().with_context(|| format!("{name} needs a value"));
        match a.as_str() {
            "-h" | "--help" => {
                print!("{USAGE}");
                return Ok(None);
            }
            "--discover" => {
                let found = discovery::discover(port, std::time::Duration::from_millis(1500));
                if found.is_empty() {
                    println!("no uulan hosts found");
                }
                for f in found {
                    println!("{}:{}  {}  (v{})", f.addr, f.port, f.name, f.version);
                    for d in f.displays {
                        println!("    display {}  {}×{}{}  {}", d.id, d.width, d.height, if d.main { " main" } else { "" }, d.name);
                    }
                }
                return Ok(None);
            }
            "--port" => port = val("--port")?.parse()?,
            "--password" => password = Some(val("--password")?),
            "--res" => {
                s.resolution = match val("--res")?.to_ascii_lowercase().as_str() {
                    "native" | "原生" => Resolution::Native,
                    "4k" | "2160p" | "2160" => Resolution::R2160,
                    "1944p" | "1944" => Resolution::R1944,
                    "1800p" | "1800" | "3k" => Resolution::R1800,
                    "2k" | "1440p" | "1440" => Resolution::R1440,
                    "1080p" | "1080" => Resolution::R1080,
                    "720p" | "720" => Resolution::R720,
                    r => bail!("unknown resolution {r}"),
                }
            }
            "--width" => w = Some(val("--width")?.parse::<u16>()?),
            "--height" => h = Some(val("--height")?.parse::<u16>()?),
            "--fps" => s.fps = val("--fps")?.parse()?,
            "--bitrate" => bitrate = Some(val("--bitrate")?.parse::<u32>()?),
            "--codec" => {
                s.codec = match val("--codec")?.to_ascii_lowercase().as_str() {
                    "auto" => CodecPref::Auto,
                    "h264" | "avc" => CodecPref::H264,
                    "hevc" | "h265" => CodecPref::Hevc,
                    c => bail!("unknown codec {c}"),
                }
            }
            "--display" => display = Some(val("--display")?.parse::<u32>()?),
            "--no-audio" => s.audio = false,
            "--no-clipboard" => s.clipboard = false,
            "--cursor-in-video" => s.cursor_in_video = true,
            "--no-swap-ctrl-cmd" => s.swap_ctrl_cmd = false,
            "--fullscreen" => s.fullscreen = true,
            "--vsync" => s.vsync = true,
            "--headless" => headless = true,
            "--dump" => dump = Some(val("--dump")?),
            "--seconds" => seconds = Some(val("--seconds")?.parse()?),
            x if x.starts_with('-') => bail!("unknown option {x}\n\n{USAGE}"),
            x => {
                if host.replace(x.to_string()).is_some() {
                    bail!("more than one host given");
                }
            }
        }
    }
    let Some(host) = host else {
        print!("{USAGE}");
        return Ok(None);
    };
    let saved = cfg.host(&host, port);
    let password = match password.or_else(|| saved.map(|h| h.password.clone()).filter(|p| !p.is_empty())) {
        Some(p) => p,
        None => bail!("--password is required (no saved password for {host})"),
    };
    let size_override = match (w, h) {
        (Some(w), Some(h)) => {
            if w < 320 || h < 240 {
                bail!("stream size out of range");
            }
            Some((w, h))
        }
        (None, None) => None,
        _ => bail!("--width and --height go together"),
    };
    if s.fps == 0 || bitrate.is_some_and(|b| b < 500) {
        bail!("stream parameters out of range");
    }
    Ok(Some(Cli {
        req: SessionRequest {
            addr: host,
            port,
            password,
            display_id: display.or(saved.map(|h| h.display_id)).unwrap_or(0),
            native: None,
            settings: s,
            hevc_available: hevc_available(),
            size_override,
            bitrate_override: bitrate,
        },
        headless,
        dump,
        seconds,
    }))
}

/// Whether this machine can decode HEVC in hardware/with the HEVC Video Extensions.
pub fn hevc_available() -> bool {
    #[cfg(windows)]
    return win::hevc_available();
    #[cfg(target_os = "macos")]
    return mac::hevc_available();
    #[cfg(target_os = "linux")]
    return linux::hevc_available();
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    return true;
}

fn main() {
    #[cfg(windows)]
    win::init_crash_diagnostics();
    #[cfg(windows)]
    uulan_core::set_log_hook(win::log_crumb);
    #[cfg(target_os = "macos")]
    mac::init();
    // Finder / LaunchServices may add a process serial number (`-psn_0_1234`) to an app bundle's
    // arguments: not ours.
    let args: Vec<String> = std::env::args().skip(1).filter(|a| !a.starts_with("-psn_")).collect();
    #[cfg(windows)]
    if !args.is_empty() {
        win::attach_console();
    }
    #[cfg(any(windows, target_os = "linux"))]
    if args.first().is_some_and(|a| a == "--host-probe") {
        #[cfg(windows)]
        host::probe();
        #[cfg(target_os = "linux")]
        linux::host::probe();
        return;
    }
    #[cfg(windows)]
    if args.first().is_some_and(|a| a == "--host-switch-test") {
        let n = |i: usize, d: u64| args.get(i).and_then(|a| a.parse().ok()).unwrap_or(d);
        host::switch_test(n(1, 20) as u32, n(2, 300));
        return;
    }
    #[cfg(windows)]
    if args.first().is_some_and(|a| a == "--decode-test") {
        if let Err(e) = win::decode_test(&args[1..]) {
            eprintln!("error: {e:#}");
            std::process::exit(1);
        }
        return;
    }
    #[cfg(any(windows, target_os = "linux"))]
    if args.first().is_some_and(|a| a == "--host") {
        if let Err(e) = run_host(&args[1..]) {
            fail(&format!("{e:#}"));
        }
        return;
    }
    if args.is_empty() || args == ["--background"] {
        let background = !args.is_empty();
        uulan_ui::run(platform(), uulan_ui::Launch { background, ..Default::default() });
        return;
    }
    let cli = match parse_args(args) {
        Ok(Some(c)) => c,
        Ok(None) => return,
        Err(e) => {
            eprintln!("error: {e:#}");
            std::process::exit(2);
        }
    };
    if cli.headless {
        if let Err(e) = run_cli(cli) {
            fail(&format!("{e:#}"));
        }
        return;
    }
    uulan_ui::run(platform(), uulan_ui::Launch { connect: Some(cli.req), ..Default::default() });
}

/// What the shared UI needs from this platform.
#[cfg(target_os = "macos")]
fn platform() -> uulan_ui::Platform {
    mac::platform()
}

/// What the shared UI needs from this platform.
#[cfg(target_os = "linux")]
fn platform() -> uulan_ui::Platform {
    linux::platform()
}

/// What the shared UI needs from this platform.
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn platform() -> uulan_ui::Platform {
    #[cfg(windows)]
    let host: Option<Arc<dyn uulan_ui::HostBackend>> = Some(Arc::new(host_backend::WinHost::default()));
    #[cfg(not(windows))]
    let host: Option<Arc<dyn uulan_ui::HostBackend>> = None;
    uulan_ui::Platform {
        device_name: std::env::var("COMPUTERNAME").unwrap_or_else(|_| "Windows".into()),
        os: if cfg!(windows) { proto::OS_WINDOWS } else { proto::OS_MAC },
        hevc_available: Arc::new(hevc_available),
        run_session: Arc::new(run_session),
        host,
        session_command: None,
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn run_session(req: SessionRequest, ctl: SessionCtl) -> SessionEnd {
    #[cfg(windows)]
    return win::run_session(req, ctl);
    #[cfg(not(windows))]
    return headless::run_session(req, ctl);
}

#[cfg(any(windows, target_os = "linux"))]
fn run_host(args: &[String]) -> Result<()> {
    #[cfg(windows)]
    let mut o = host::HostOptions::default();
    #[cfg(target_os = "linux")]
    let mut o = linux::host::HostOptions::default();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut val = |name: &str| it.next().cloned().with_context(|| format!("{name} needs a value"));
        match a.as_str() {
            "--port" => o.port = val("--port")?.parse()?,
            "--password" => o.password = val("--password")?,
            "--max-fps" => o.max_fps = val("--max-fps")?.parse()?,
            "--debug" => std::env::set_var("UULAN_ENC_DEBUG", "1"),
            x => bail!("unknown host option {x}\n\n{USAGE}"),
        }
    }
    if o.password.is_empty() {
        bail!("--host needs --password");
    }
    #[cfg(windows)]
    return host::run(o);
    #[cfg(target_os = "linux")]
    return linux::host::run(o);
}

fn fail(msg: &str) -> ! {
    eprintln!("error: {msg}");
    #[cfg(windows)]
    win::error_box(msg);
    std::process::exit(1);
}

fn run_cli(cli: Cli) -> Result<()> {
    let mut cli = cli;
    cli.req.resolve_native();
    if cli.headless {
        let r = &cli.req;
        let client = net::connect(&r.addr, r.port, &r.params(false))?;
        client.signal_video_ready();
        let i = &client.info;
        eprintln!(
            "connected to {}: {} {}x{}@{} {} kbps, audio {}, clipboard {}",
            i.host_name,
            if i.hevc { "HEVC" } else { "H.264" },
            i.width,
            i.height,
            i.fps,
            i.bitrate_kbps,
            i.audio,
            i.clipboard
        );
        return headless::run(client, &headless::HeadlessOptions { dump: cli.dump, seconds: cli.seconds });
    }
    let _ = SessionCtl::default();
    bail!("the viewer window opens from the main window; use --headless here");
}
