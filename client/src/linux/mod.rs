//! Linux platform backend: X11/Wayland host, X11/XWayland viewer, GStreamer codecs,
//! PulseAudio/PipeWire audio, and clipboard sync.

pub mod audio;
pub mod clipboard;
pub mod gst;
pub mod host;
pub mod keymap;
pub mod viewer;

use crate::proto::OS_LINUX;
use std::sync::Arc;

pub fn hevc_available() -> bool {
    viewer::hevc_available()
}

pub fn platform() -> uulan_ui::Platform {
    uulan_ui::Platform {
        device_name: host::device_name(),
        os: OS_LINUX,
        hevc_available: Arc::new(hevc_available),
        run_session: Arc::new(viewer::run_session),
        host: Some(Arc::new(host::LinuxHost::default())),
        session_command: None,
    }
}
