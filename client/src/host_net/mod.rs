//! Shared host networking, pacing, NACK retransmission, and adaptive bitrate control
//! used by both the Windows and Linux hosts.

pub mod adapt;
pub mod udp;

use std::io::Write;
use std::sync::Mutex;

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

pub fn open_log_named(name: &str) {
    if let Some(dir) = crate::config::data_dir() {
        let _ = std::fs::create_dir_all(&dir);
        if let Ok(f) = std::fs::File::create(dir.join(name)) {
            *LOG.lock().unwrap() = Some(f);
        }
    }
}
