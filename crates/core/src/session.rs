//! What the launcher (or the command line) hands to a viewer session, and what it gets back.

use crate::config::Settings;
use crate::net::Params;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

#[derive(Clone)]
pub struct SessionRequest {
    pub addr: String,
    pub port: u16,
    pub password: String,
    /// 0 = the host's main display.
    pub display_id: u32,
    /// Native pixel size of the chosen display if known (discovery), for the bitrate estimate.
    pub native: Option<(u32, u32)>,
    pub settings: Settings,
    pub hevc_available: bool,
    /// Command-line overrides; cleared as soon as the user picks a preset in the session menu.
    pub size_override: Option<(u16, u16)>,
    pub bitrate_override: Option<u32>,
}

/// Why the host closed the session (T_BYE).
pub fn bye_message(code: u8) -> &'static str {
    match code {
        crate::proto::BYE_REPLACED => "另一台设备连接了被控端，本会话已被顶替",
        crate::proto::BYE_CLOSED_ON_HOST => "被控端那边断开了连接",
        _ => "被控端结束了会话",
    }
}

impl SessionRequest {
    /// Asks the host for its display sizes if the launcher didn't know them, so that
    /// "native"/4K picks the right codec and bitrate.
    pub fn resolve_native(&mut self) {
        if self.native.is_some() {
            return;
        }
        if let Some(f) = crate::discovery::probe(&self.addr, self.port, std::time::Duration::from_millis(500)) {
            let d = f.displays.iter().find(|d| d.id == self.display_id).or_else(|| f.displays.iter().find(|d| d.main));
            self.native = d.map(|d| (d.width as u32, d.height as u32));
        }
    }

    pub fn params(&self, game_mode: bool) -> Params {
        let mut p = self.settings.to_params(&self.password, self.display_id, self.native, self.hevc_available);
        if let Some((w, h)) = self.size_override {
            p.width = w;
            p.height = h;
            if self.settings.codec == crate::config::CodecPref::Auto {
                p.hevc = self.hevc_available && w as u64 * h as u64 > 2560 * 1600;
            }
        }
        if let Some(b) = self.bitrate_override {
            p.bitrate_kbps = b;
        }
        // Game mode moves the Mac pointer relatively; without a local cursor the user
        // would not see it, so draw it into the video.
        p.cursor_in_video |= game_mode;
        p
    }
}

pub struct SessionEnd {
    /// Settings as changed from the in-session menu (to be saved).
    pub settings: Settings,
    pub display_id: u32,
    /// Host name reported by the host, if we got that far.
    pub host_name: Option<String>,
    /// Display list reported by the host.
    pub displays: Vec<crate::proto::DisplayInfo>,
    /// OS_MAC / OS_WINDOWS reported by the host.
    pub host_os: Option<u8>,
    pub error: Option<String>,
}

/// Shared between a running session and the launcher.
#[derive(Clone, Default)]
pub struct SessionCtl {
    /// Set by the launcher to end the session.
    pub stop: Arc<AtomicBool>,
    /// Set by the session once the first connection succeeded.
    pub connected: Arc<AtomicBool>,
    /// One-line live status for the launcher (non-Windows viewer).
    pub status: Arc<Mutex<String>>,
    /// Wakes the launcher's UI.
    pub notify: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl SessionCtl {
    pub fn notify(&self) {
        if let Some(n) = &self.notify {
            n();
        }
    }
}
