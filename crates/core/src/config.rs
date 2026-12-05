//! Persistent settings, quality presets and remembered devices.

use crate::net::Params;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Resolution {
    Native,
    R2160,
    R1944,
    R1800,
    R1440,
    R1080,
    R720,
}

impl Resolution {
    pub const ALL: [Resolution; 7] = [
        Resolution::Native,
        Resolution::R2160,
        Resolution::R1944,
        Resolution::R1800,
        Resolution::R1440,
        Resolution::R1080,
        Resolution::R720,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Resolution::Native => "原生分辨率",
            Resolution::R2160 => "4K  3840×2160",
            Resolution::R1944 => "1944p  3456×1944",
            Resolution::R1800 => "1800p  3200×1800",
            Resolution::R1440 => "2K  2560×1440",
            Resolution::R1080 => "1080p  1920×1080",
            Resolution::R720 => "720p  1280×720",
        }
    }

    /// What we ask the host for (0x0 = native). The host keeps its aspect ratio and
    /// never upscales, so on a 16:10 Mac "4K" means "as close to 4K as the panel allows".
    pub fn request(self) -> (u16, u16) {
        match self {
            Resolution::Native => (0, 0),
            Resolution::R2160 => (3840, 2160),
            Resolution::R1944 => (3456, 1944),
            Resolution::R1800 => (3200, 1800),
            Resolution::R1440 => (2560, 1440),
            Resolution::R1080 => (1920, 1080),
            Resolution::R720 => (1280, 720),
        }
    }

    /// Best guess of the stream size before connecting (for the bitrate estimate).
    pub fn estimate(self, native: Option<(u32, u32)>) -> (u32, u32) {
        let (nw, nh) = native.unwrap_or((2560, 1440));
        let (rw, rh) = self.request();
        if rw == 0 {
            return (nw, nh);
        }
        let s = (rw as f64 / nw as f64).min(rh as f64 / nh as f64).min(1.0);
        ((nw as f64 * s).round() as u32, (nh as f64 * s).round() as u32)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Quality {
    Smooth,
    High,
    Ultra,
    Original,
    Custom,
}

impl Quality {
    pub const ALL: [Quality; 5] = [Quality::Smooth, Quality::High, Quality::Ultra, Quality::Original, Quality::Custom];

    pub fn label(self) -> &'static str {
        match self {
            Quality::Smooth => "流畅",
            Quality::High => "高清",
            Quality::Ultra => "超清",
            Quality::Original => "原画",
            Quality::Custom => "自定义",
        }
    }

    /// Bits per pixel per frame. Screen content compresses well; "原画" is visually lossless.
    fn bpp(self) -> f64 {
        match self {
            Quality::Smooth => 0.04,
            Quality::High => 0.08,
            Quality::Ultra => 0.15,
            Quality::Original | Quality::Custom => 0.30,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CodecPref {
    Auto,
    H264,
    Hevc,
}

impl CodecPref {
    pub const ALL: [CodecPref; 3] = [CodecPref::Auto, CodecPref::H264, CodecPref::Hevc];

    pub fn label(self) -> &'static str {
        match self {
            CodecPref::Auto => "自动",
            CodecPref::H264 => "H.264",
            CodecPref::Hevc => "HEVC (H.265)",
        }
    }
}

pub const FPS_CHOICES: [u16; 5] = [30, 60, 90, 120, 144];

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub resolution: Resolution,
    pub fps: u16,
    pub quality: Quality,
    pub custom_mbps: u32,
    pub codec: CodecPref,
    pub audio: bool,
    pub clipboard: bool,
    pub cursor_in_video: bool,
    pub swap_ctrl_cmd: bool,
    pub fullscreen: bool,
    pub vsync: bool,
    pub show_stats: bool,
    /// Fullscreen: the edge tab / toolbar on the top edge.
    pub show_toolbar: bool,
    /// Fullscreen edge tab position along the top edge (0 = left, 1 = right).
    pub edge_pos: f32,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            resolution: Resolution::R1440,
            fps: 120,
            quality: Quality::Ultra,
            custom_mbps: 80,
            codec: CodecPref::Auto,
            audio: true,
            clipboard: true,
            cursor_in_video: false,
            swap_ctrl_cmd: true,
            fullscreen: false,
            vsync: false,
            show_stats: true,
            show_toolbar: true,
            edge_pos: 0.5,
        }
    }
}

impl Settings {
    pub fn bitrate_kbps(&self, size: (u32, u32)) -> u32 {
        if self.quality == Quality::Custom {
            return self.custom_mbps.clamp(2, 400) * 1000;
        }
        let px = size.0 as f64 * size.1 as f64 * self.fps as f64;
        ((px * self.quality.bpp() / 1000.0) as u32).clamp(3_000, 400_000)
    }

    /// HEVC for anything above ~4 MP (4K): Apple's H.264 encoder needs ~23 ms per 4K
    /// frame, HEVC ~10 ms. H.264 otherwise: lowest latency and decodes everywhere.
    pub fn use_hevc(&self, size: (u32, u32), hevc_available: bool) -> bool {
        match self.codec {
            CodecPref::H264 => false,
            CodecPref::Hevc => true,
            CodecPref::Auto => hevc_available && size.0 as u64 * size.1 as u64 > 2560 * 1600,
        }
    }

    pub fn to_params(&self, password: &str, display_id: u32, native: Option<(u32, u32)>, hevc_available: bool) -> Params {
        let (w, h) = self.resolution.request();
        let size = self.resolution.estimate(native);
        Params {
            width: w,
            height: h,
            fps: self.fps,
            bitrate_kbps: self.bitrate_kbps(size),
            hevc: self.use_hevc(size, hevc_available),
            cursor_in_video: self.cursor_in_video,
            audio: self.audio,
            clipboard: self.clipboard,
            display_id,
            password: password.to_string(),
            swap_ctrl_cmd: self.swap_ctrl_cmd,
            viewport: None,
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SavedHost {
    pub addr: String,
    pub port: u16,
    pub name: String,
    pub password: String,
    pub display_id: u32,
    pub last_used: u64,
    /// OS_MAC / OS_WINDOWS as last reported by the host; None if never seen.
    pub os: Option<u8>,
}

/// This computer as a host ("允许被控").
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct HostConfig {
    pub enabled: bool,
    pub password: String,
    pub port: u16,
}

impl Default for HostConfig {
    fn default() -> Self {
        HostConfig { enabled: false, password: String::new(), port: crate::proto::DEFAULT_PORT }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct UiConfig {
    /// Closing the main window keeps uulan running in the tray / menu bar.
    pub close_to_tray: bool,
    /// Hide the main window while a remote session is open.
    pub hide_during_session: bool,
    /// Light / dark: the main window and the session window's title bar.
    pub appearance: Appearance,
}

impl Default for UiConfig {
    fn default() -> Self {
        UiConfig { close_to_tray: true, hide_during_session: true, appearance: Appearance::System }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Appearance {
    /// Follows the system's light / dark setting, also when it changes.
    #[default]
    System,
    Light,
    Dark,
}

/// The appearance the app currently uses (set by the main window; read by the Windows session
/// window, which runs in the same process).
static CURRENT_APPEARANCE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

impl Appearance {
    pub const ALL: [Appearance; 3] = [Appearance::System, Appearance::Light, Appearance::Dark];

    pub fn set_current(self) {
        CURRENT_APPEARANCE.store(self as u8, std::sync::atomic::Ordering::Relaxed);
    }

    pub fn current() -> Appearance {
        match CURRENT_APPEARANCE.load(std::sync::atomic::Ordering::Relaxed) {
            1 => Appearance::Light,
            2 => Appearance::Dark,
            _ => Appearance::System,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Appearance::System => "跟随系统",
            Appearance::Light => "浅色",
            Appearance::Dark => "深色",
        }
    }
}

/// config.json, the same format on every platform.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Viewer defaults (also changed from the in-session menu).
    pub settings: Settings,
    /// Recently used hosts, newest first.
    pub hosts: Vec<SavedHost>,
    pub host: HostConfig,
    pub ui: UiConfig,
}

/// Windows: %APPDATA%\uulan; macOS: ~/Library/Application Support/uulan; else ~/.config/uulan.
pub fn data_dir() -> Option<PathBuf> {
    let base = if cfg!(windows) {
        std::env::var_os("APPDATA").map(PathBuf::from)
    } else if cfg!(target_os = "macos") {
        std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Library/Application Support"))
    } else {
        std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config"))
    }?;
    Some(base.join("uulan"))
}

fn path() -> Option<PathBuf> {
    Some(data_dir()?.join("config.json"))
}

/// A random 6-digit password for a new host.
pub fn new_password() -> String {
    use std::hash::{BuildHasher, Hasher};
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0));
    format!("{:06}", h.finish() % 1_000_000)
}

impl Config {
    /// Whether a config file was ever saved here (false on a fresh install: time to migrate).
    pub fn exists() -> bool {
        path().is_some_and(|p| p.exists())
    }

    pub fn load() -> Config {
        path()
            .and_then(|p| std::fs::read(p).ok())
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) {
        if let Some(p) = path() {
            if let Some(dir) = p.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            if let Ok(b) = serde_json::to_vec_pretty(self) {
                // Write-then-rename: a crash mid-write must not wipe saved hosts and passwords.
                let tmp = p.with_extension("json.tmp");
                if std::fs::write(&tmp, b).is_ok() {
                    let _ = std::fs::rename(&tmp, &p);
                }
            }
        }
    }

    pub fn host(&self, addr: &str, port: u16) -> Option<&SavedHost> {
        self.hosts.iter().find(|h| h.addr == addr && h.port == port)
    }

    pub fn remember(&mut self, h: SavedHost) {
        self.hosts.retain(|x| !(x.addr == h.addr && x.port == h.port));
        self.hosts.insert(0, h);
        self.hosts.truncate(20);
    }
}

pub fn unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}
