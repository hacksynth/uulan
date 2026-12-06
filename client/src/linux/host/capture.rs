//! Linux host screen capture:
//! - X11: MIT-SHM `GetImage` (`x11rb`) with automatic fallback to standard `GetImage`.
//! - Wayland: GStreamer `pipewiresrc` fed by `xdg-desktop-portal` ScreenCast FD + node_id.

use super::displays::Display;
use super::portal::PortalSession;
use crate::linux::gst::Pipeline;
use crate::net::now_us;
use anyhow::{anyhow, bail, Context, Result};
use std::os::fd::{AsFd, AsRawFd};
use std::sync::Arc;
use zbus::zvariant::OwnedFd;
use x11rb::connection::Connection;
use x11rb::protocol::shm::ConnectionExt as _;
use x11rb::protocol::xproto::{ConnectionExt as _, ImageFormat, Window};
use x11rb::rust_connection::RustConnection;

pub struct CapturedFrame {
    pub data: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub capture_us: u64,
}

pub enum Capture {
    X11(X11Capture),
    Wayland(WaylandCapture),
}

impl Capture {
    pub fn new(display: &Display, portal: Option<Arc<PortalSession>>) -> Result<Self> {
        if let Some(p) = portal {
            Ok(Capture::Wayland(WaylandCapture::new(p)?))
        } else {
            Ok(Capture::X11(X11Capture::new(display)?))
        }
    }

    pub fn native(&self) -> (u32, u32) {
        match self {
            Capture::X11(c) => (c.width, c.height),
            Capture::Wayland(c) => (c.width, c.height),
        }
    }

    pub fn backend_name(&self) -> &'static str {
        match self {
            Capture::X11(c) => {
                if c.shm.is_some() {
                    "X11 MIT-SHM"
                } else {
                    "X11 GetImage"
                }
            }
            Capture::Wayland(_) => "Wayland PipeWire",
        }
    }

    pub fn has_image(&self) -> bool {
        match self {
            Capture::X11(c) => c.last_frame.is_some(),
            Capture::Wayland(c) => c.last_frame.is_some(),
        }
    }

    /// Acquires the latest frame (or returns None if unchanged/timed out).
    /// When `force` is true, returns the last captured frame even if the desktop is static.
    pub fn acquire(&mut self, timeout_ms: u32, force: bool) -> Result<Option<CapturedFrame>> {
        match self {
            Capture::X11(c) => c.acquire(timeout_ms, force),
            Capture::Wayland(c) => c.acquire(timeout_ms, force),
        }
    }
}

struct ShmSegment {
    seg: u32,
    ptr: *mut u8,
    size: usize,
}

unsafe impl Send for ShmSegment {}

impl ShmSegment {
    fn new(conn: &RustConnection, size: usize) -> Result<Self> {
        let shmid = unsafe { libc::shmget(libc::IPC_PRIVATE, size, libc::IPC_CREAT | 0o600) };
        if shmid < 0 {
            bail!("shmget({size}) failed");
        }
        let ptr = unsafe { libc::shmat(shmid, std::ptr::null(), 0) };
        // Mark for removal immediately so the segment is cleaned up even on crash.
        unsafe {
            libc::shmctl(shmid, libc::IPC_RMID, std::ptr::null_mut());
        }
        if ptr == (-1isize) as *mut libc::c_void {
            bail!("shmat failed");
        }
        let seg = conn.generate_id()?;
        let attach_res = match conn.shm_attach(seg, shmid as u32, false) {
            Ok(c) => c.check().map_err(|e| anyhow!("{e}")),
            Err(e) => Err(anyhow!("{e}")),
        };
        if let Err(e) = attach_res {
            unsafe {
                libc::shmdt(ptr);
            }
            return Err(anyhow!("X11 shm_attach failed: {e}"));
        }
        Ok(ShmSegment { seg, ptr: ptr as *mut u8, size })
    }
}

pub struct X11Capture {
    conn: RustConnection,
    root: Window,
    x: i16,
    y: i16,
    width: u32,
    height: u32,
    shm: Option<ShmSegment>,
    last_hash: u64,
    last_frame: Option<Vec<u8>>,
}

impl X11Capture {
    fn new(display: &Display) -> Result<Self> {
        let (conn, screen_num) = x11rb::connect(None).context("connect to X11 display")?;
        let root = conn.setup().roots[screen_num].root;
        let width = display.width().max(2);
        let height = display.height().max(2);
        let size = (width as usize) * (height as usize) * 4;
        let shm = ShmSegment::new(&conn, size).ok();
        Ok(X11Capture {
            conn,
            root,
            x: display.rect.left as i16,
            y: display.rect.top as i16,
            width,
            height,
            shm,
            last_hash: 0,
            last_frame: None,
        })
    }

    fn acquire(&mut self, timeout_ms: u32, force: bool) -> Result<Option<CapturedFrame>> {
        let capture_us = now_us();
        let data = if let Some(shm) = &self.shm {
            self.conn
                .shm_get_image(
                    self.root,
                    self.x,
                    self.y,
                    self.width as u16,
                    self.height as u16,
                    !0u32,
                    ImageFormat::Z_PIXMAP.into(),
                    shm.seg,
                    0,
                )?
                .reply()
                .context("X11 shm_get_image")?;
            unsafe { std::slice::from_raw_parts(shm.ptr, shm.size) }.to_vec()
        } else {
            let reply = self
                .conn
                .get_image(
                    ImageFormat::Z_PIXMAP,
                    self.root,
                    self.x,
                    self.y,
                    self.width as u16,
                    self.height as u16,
                    !0u32,
                )?
                .reply()
                .context("X11 get_image")?;
            reply.data
        };

        let hash = fast_sample_hash(&data);
        let changed = self.last_frame.is_none() || hash != self.last_hash;
        if !changed && !force {
            if timeout_ms > 0 {
                std::thread::sleep(std::time::Duration::from_millis(timeout_ms.min(8) as u64));
            }
            return Ok(None);
        }
        self.last_hash = hash;
        self.last_frame = Some(data.clone());
        Ok(Some(CapturedFrame { data, width: self.width, height: self.height, capture_us }))
    }
}

impl Drop for X11Capture {
    fn drop(&mut self) {
        if let Some(shm) = self.shm.take() {
            let _ = self.conn.shm_detach(shm.seg);
            let _ = self.conn.flush();
            unsafe {
                libc::shmdt(shm.ptr as *const libc::c_void);
            }
        }
    }
}

pub struct WaylandCapture {
    // Dropped first so pipewiresrc stops before closing the PipeWire remote FD or portal session.
    pipeline: Pipeline,
    _pw_fd: OwnedFd,
    _portal: Arc<PortalSession>,
    width: u32,
    height: u32,
    last_frame: Option<Vec<u8>>,
    initial_pending: bool,
}

impl WaylandCapture {
    fn new(portal: Arc<PortalSession>) -> Result<Self> {
        let pw_fd = portal.open_pipewire_remote()?;
        let desc = format!(
            "pipewiresrc fd={} path={} do-timestamp=true keepalive-time=1000 ! videoconvert ! video/x-raw,format=BGRx ! appsink name=sink sync=false drop=true max-buffers=1 emit-signals=false",
            pw_fd.as_fd().as_raw_fd(),
            portal.node_id
        );
        let pipeline = Pipeline::start(&desc, None, Some("sink"), None)
            .context("start Wayland PipeWire capture pipeline (install gst-plugin-pipewire)")?;
        let mut cap = WaylandCapture {
            pipeline,
            _pw_fd: pw_fd,
            width: portal.width.max(2),
            height: portal.height.max(2),
            _portal: portal,
            last_frame: None,
            initial_pending: false,
        };
        // Pull the first frame (up to 3s) to lock onto the exact PipeWire negotiated dimensions.
        if let Some(sample) = cap.pipeline.api().pull_sample(cap.pipeline.appsink.unwrap(), 3_000_000_000) {
            if sample.width >= 2 && sample.height >= 2 {
                cap.width = sample.width;
                cap.height = sample.height;
            }
            cap.last_frame = Some(sample.data);
            cap.initial_pending = true;
        }
        Ok(cap)
    }

    fn acquire(&mut self, timeout_ms: u32, force: bool) -> Result<Option<CapturedFrame>> {
        let sink = self.pipeline.appsink.unwrap();
        let timeout_ns = (timeout_ms.max(1) as u64) * 1_000_000;
        if let Some(sample) = self.pipeline.api().pull_sample(sink, timeout_ns) {
            if sample.width >= 2 && sample.height >= 2 {
                self.width = sample.width;
                self.height = sample.height;
            }
            self.last_frame = Some(sample.data.clone());
            self.initial_pending = false;
            return Ok(Some(CapturedFrame {
                data: sample.data,
                width: self.width,
                height: self.height,
                capture_us: now_us(),
            }));
        }
        if force || self.initial_pending {
            self.initial_pending = false;
            if let Some(data) = self.last_frame.clone() {
                return Ok(Some(CapturedFrame {
                    data,
                    width: self.width,
                    height: self.height,
                    capture_us: now_us(),
                }));
            }
        }
        Ok(None)
    }
}

/// Fast strided FNV-like sample hash to skip re-encoding an untouched desktop.
fn fast_sample_hash(data: &[u8]) -> u64 {
    let mut h = 0xcbf29ce484222325u64;
    let step = (data.len() / 2048).max(16) & !7;
    let mut i = 0;
    while i + 8 <= data.len() {
        let v = u64::from_ne_bytes(data[i..i + 8].try_into().unwrap());
        h ^= v;
        h = h.wrapping_mul(0x100000001b3);
        i += step;
    }
    h
}
