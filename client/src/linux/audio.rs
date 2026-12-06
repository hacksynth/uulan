//! Low-latency Linux audio playback (viewer) and system audio loopback capture (host)
//! via dynamically loaded `libpulse-simple.so.0` (works on both PipeWire-Pulse and PulseAudio).

use crate::net::{now_us, AudioQueue};
use libloading::Library;
use std::ffi::{c_char, c_int, c_void, CString};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, OnceLock};
use std::thread::JoinHandle;
use std::time::Duration;

const PA_SAMPLE_S16LE: c_int = 3;
const PA_STREAM_PLAYBACK: c_int = 1;
const PA_STREAM_RECORD: c_int = 2;

const SAMPLE_RATE: u32 = 48_000;
const CHANNELS: u8 = 2;
const CHUNK_FRAMES: usize = 240; // 5 ms at 48 kHz
const CHUNK_SAMPLES: usize = CHUNK_FRAMES * CHANNELS as usize;
const CHUNK_BYTES: usize = CHUNK_SAMPLES * 2;

#[repr(C)]
struct PaSampleSpec {
    format: c_int,
    rate: u32,
    channels: u8,
}

#[repr(C)]
struct PaBufferAttr {
    maxlength: u32,
    tlength: u32,
    prebuf: u32,
    minreq: u32,
    fragsize: u32,
}

struct PulseApi {
    _lib: Library,
    pa_simple_new: unsafe extern "C" fn(
        *const c_char,
        *const c_char,
        c_int,
        *const c_char,
        *const c_char,
        *const PaSampleSpec,
        *const c_void,
        *const PaBufferAttr,
        *mut c_int,
    ) -> *mut c_void,
    pa_simple_write: unsafe extern "C" fn(*mut c_void, *const c_void, usize, *mut c_int) -> c_int,
    pa_simple_read: unsafe extern "C" fn(*mut c_void, *mut c_void, usize, *mut c_int) -> c_int,
    pa_simple_free: unsafe extern "C" fn(*mut c_void),
}

unsafe impl Send for PulseApi {}
unsafe impl Sync for PulseApi {}

static PULSE: OnceLock<Option<PulseApi>> = OnceLock::new();

fn pulse() -> Option<&'static PulseApi> {
    PULSE
        .get_or_init(|| unsafe {
            let lib = Library::new("libpulse-simple.so.0").ok()?;
            let pa_simple_new = *lib.get(b"pa_simple_new\0").ok()?;
            let pa_simple_write = *lib.get(b"pa_simple_write\0").ok()?;
            let pa_simple_read = *lib.get(b"pa_simple_read\0").ok()?;
            let pa_simple_free = *lib.get(b"pa_simple_free\0").ok()?;
            Some(PulseApi { _lib: lib, pa_simple_new, pa_simple_write, pa_simple_read, pa_simple_free })
        })
        .as_ref()
}

/// Viewer audio playback thread; stops cleanly when dropped.
pub struct Player {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Player {
    pub fn start(queue: Arc<AudioQueue>) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let st = stop.clone();
        let thread = std::thread::Builder::new()
            .name("linux-audio-play".into())
            .spawn(move || play_loop(queue, st))
            .ok();
        Player { stop, thread }
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.stop.store(true, Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn play_loop(queue: Arc<AudioQueue>, stop: Arc<AtomicBool>) {
    let Some(pa) = pulse() else { return };
    let spec = PaSampleSpec { format: PA_SAMPLE_S16LE, rate: SAMPLE_RATE, channels: CHANNELS };
    let attr = PaBufferAttr {
        maxlength: (CHUNK_BYTES * 8) as u32, // 40 ms cap
        tlength: (CHUNK_BYTES * 4) as u32,   // 20 ms target
        prebuf: (CHUNK_BYTES * 2) as u32,    // 10 ms prebuf
        minreq: CHUNK_BYTES as u32,          // 5 ms
        fragsize: u32::MAX,
    };
    let app = CString::new("uulan").unwrap();
    let stream = CString::new("Remote Audio").unwrap();
    let mut err: c_int = 0;
    let handle = unsafe {
        (pa.pa_simple_new)(
            std::ptr::null(),
            app.as_ptr(),
            PA_STREAM_PLAYBACK,
            std::ptr::null(),
            stream.as_ptr(),
            &spec,
            std::ptr::null(),
            &attr,
            &mut err,
        )
    };
    if handle.is_null() {
        return;
    }

    let mut pcm = [0i16; CHUNK_SAMPLES];
    let mut started = false;
    while !stop.load(Relaxed) {
        if !started {
            if queue.queued_ms() < 15 {
                std::thread::sleep(Duration::from_millis(5));
                continue;
            }
            started = true;
        }
        // Drop excess audio if playback fell behind > 60 ms.
        while queue.queued_ms() > 60 {
            queue.pop(&mut pcm, 0);
        }
        queue.pop(&mut pcm, 0);
        let rc = unsafe { (pa.pa_simple_write)(handle, pcm.as_ptr() as *const c_void, CHUNK_BYTES, &mut err) };
        if rc < 0 {
            break;
        }
    }
    unsafe {
        (pa.pa_simple_free)(handle);
    }
}

/// Finds the default PulseAudio/PipeWire-Pulse sink monitor source name for system loopback capture.
fn default_monitor_source() -> String {
    if let Ok(out) = Command::new("pactl").args(["get-default-sink"]).output() {
        if out.status.success() {
            let sink = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !sink.is_empty() {
                return format!("{sink}.monitor");
            }
        }
    }
    "@DEFAULT_MONITOR@".into()
}

/// Host system audio loopback capture loop (48 kHz stereo s16le, 5 ms chunks).
pub fn capture_loop<F>(stop: &AtomicBool, mut on_chunk: F)
where
    F: FnMut(&[i16], u64),
{
    let Some(pa) = pulse() else {
        crate::host_net::log("audio: libpulse-simple.so.0 not found; host audio disabled");
        return;
    };
    let spec = PaSampleSpec { format: PA_SAMPLE_S16LE, rate: SAMPLE_RATE, channels: CHANNELS };
    let attr = PaBufferAttr {
        maxlength: (CHUNK_BYTES * 8) as u32,
        tlength: u32::MAX,
        prebuf: u32::MAX,
        minreq: u32::MAX,
        fragsize: CHUNK_BYTES as u32,
    };
    let app = CString::new("uulan").unwrap();
    let stream = CString::new("System Audio").unwrap();
    let monitor = default_monitor_source();
    let dev = CString::new(monitor.as_str()).ok();
    let mut err: c_int = 0;
    let handle = unsafe {
        (pa.pa_simple_new)(
            std::ptr::null(),
            app.as_ptr(),
            PA_STREAM_RECORD,
            dev.as_ref().map_or(std::ptr::null(), |c| c.as_ptr()),
            stream.as_ptr(),
            &spec,
            std::ptr::null(),
            &attr,
            &mut err,
        )
    };
    if handle.is_null() {
        crate::host_net::log(format!("audio: failed to open PulseAudio monitor \"{monitor}\" (err {err})"));
        return;
    }
    crate::host_net::log(format!("audio: capturing from \"{monitor}\" (48 kHz stereo)"));
    let mut pcm = [0i16; CHUNK_SAMPLES];
    while !stop.load(Relaxed) {
        let rc = unsafe { (pa.pa_simple_read)(handle, pcm.as_mut_ptr() as *mut c_void, CHUNK_BYTES, &mut err) };
        if rc < 0 {
            break;
        }
        on_chunk(&pcm, now_us());
    }
    unsafe {
        (pa.pa_simple_free)(handle);
    }
}
