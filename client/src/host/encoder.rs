//! Hardware H.264/HEVC encoding through the GPU vendor's Media Foundation encoder (NVENC, AMF,
//! Quick Sync), fed with NV12 textures straight from the capture device.
//!
//! These encoders are asynchronous MFTs: they ask for input (METransformNeedInput) and announce
//! output (METransformHaveOutput) through events. An event thread pulls the output; the capture
//! thread only submits a frame when the encoder has asked for one, so it always gets the newest
//! picture instead of a queue of stale ones.

use crate::net::now_us;
use anyhow::{anyhow, bail, Context, Result};
use std::collections::VecDeque;
use std::mem::ManuallyDrop;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use windows::core::{Interface, GUID, PWSTR, VARIANT};
use windows::Win32::Foundation::BOOL;
use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11Texture2D};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::CoTaskMemFree;

pub struct Encoded {
    pub data: Vec<u8>,
    pub key: bool,
    pub capture_us: u64,
    pub id: u32,
}

pub type Output = Arc<dyn Fn(Encoded) + Send + Sync>;

#[derive(Default)]
pub struct EncStats {
    pub frames: AtomicU64,
    pub keyframes: AtomicU64,
    pub encode_us_sum: AtomicU64,
}

/// Media Foundation objects are free-threaded (COM is initialised MTA on every thread here).
struct Com<T>(T);
unsafe impl<T> Send for Com<T> {}
unsafe impl<T> Sync for Com<T> {}
impl<T> std::ops::Deref for Com<T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.0
    }
}

struct Inner {
    mft: Com<IMFTransform>,
    codec: Option<Com<ICodecAPI>>,
    /// Serialises ProcessInput / ProcessOutput.
    call: Mutex<()>,
    credit: Mutex<u32>,
    cv: Condvar,
    provides_samples: bool,
    out_bytes: u32,
    hevc: bool,
    next_id: Arc<AtomicU32>,
    out: Output,
    frame_dur: AtomicI64,
    force_key: AtomicBool,
    /// Being torn down: what the encoder still returns is pulled and thrown away.
    draining: AtomicBool,
    stop: AtomicBool,
    last_time: AtomicI64,
    submits: Mutex<VecDeque<(i64, u64)>>,
    stats: Arc<EncStats>,
}

#[allow(dead_code)]
pub struct Encoder {
    inner: Arc<Inner>,
    /// Disconnected once the event thread has exited and let go of the MFT.
    events_done: mpsc::Receiver<()>,
    /// The hardware MFT's activation object: ShutdownObject ends the encoder session.
    activate: Com<IMFActivate>,
    _manager: Com<IMFDXGIDeviceManager>,
    pub width: u32,
    pub height: u32,
    pub hevc: bool,
    pub name: String,
}

unsafe fn enum_hw(subtype: GUID) -> Vec<IMFActivate> {
    let input = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: MFVideoFormat_NV12 };
    let output = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: subtype };
    let mut list: *mut Option<IMFActivate> = std::ptr::null_mut();
    let mut n = 0u32;
    let flags = MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER;
    if MFTEnumEx(MFT_CATEGORY_VIDEO_ENCODER, flags, Some(&input), Some(&output), &mut list, &mut n).is_err()
        || list.is_null()
    {
        return Vec::new();
    }
    let v = std::slice::from_raw_parts_mut(list, n as usize).iter_mut().filter_map(|a| a.take()).collect();
    CoTaskMemFree(Some(list as *const _));
    v
}

unsafe fn attr_string(a: &IMFActivate, key: &GUID) -> String {
    let mut p = PWSTR::null();
    let mut len = 0u32;
    if a.GetAllocatedString(key, &mut p, &mut len).is_err() || p.is_null() {
        return String::new();
    }
    let s = p.to_string().unwrap_or_default();
    CoTaskMemFree(Some(p.0 as *const _));
    s
}

/// Lists the hardware encoders (for --host-probe).
pub fn describe() -> Vec<String> {
    let mut out = Vec::new();
    unsafe {
        for (name, sub) in [("H.264", MFVideoFormat_H264), ("HEVC", MFVideoFormat_HEVC)] {
            for a in enum_hw(sub) {
                out.push(format!(
                    "{name}: {} ({})",
                    attr_string(&a, &MFT_FRIENDLY_NAME_Attribute),
                    attr_string(&a, &MFT_ENUM_HARDWARE_VENDOR_ID_Attribute)
                ));
            }
        }
    }
    out
}

fn debug() -> bool {
    static D: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *D.get_or_init(|| std::env::var_os("UULAN_ENC_DEBUG").is_some())
}

unsafe fn configure(c: &ICodecAPI, fps: u32, kbps: u32) {
    let set = |g: &GUID, v: VARIANT| {
        let r = c.SetValue(g, &v);
        if debug() {
            let back = c.GetValue(g).map(|v| format!("{v:?}")).unwrap_or_else(|e| format!("get {e}"));
            super::log(format!("codecapi {g:?} set={:?} now={back}", r.err().map(|e| e.code())));
        }
    };
    set(&CODECAPI_AVLowLatencyMode, VARIANT::from(true));
    set(&CODECAPI_AVEncCommonRateControlMode, VARIANT::from(eAVEncCommonRateControlMode_CBR.0 as u32));
    set(&CODECAPI_AVEncCommonMeanBitRate, VARIANT::from(kbps.saturating_mul(1000)));
    // Keyframes only on request (loss, new viewer): an endless GOP.
    set(&CODECAPI_AVEncMPVGOPSize, VARIANT::from(fps.max(1) * 600));
    set(&CODECAPI_AVEncMPVDefaultBPictureCount, VARIANT::from(0u32));
}

unsafe fn video_type(subtype: &GUID, w: u32, h: u32, fps: u32) -> Result<IMFMediaType> {
    let t = MFCreateMediaType()?;
    t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
    t.SetGUID(&MF_MT_SUBTYPE, subtype)?;
    t.SetUINT64(&MF_MT_FRAME_SIZE, ((w as u64) << 32) | h as u64)?;
    t.SetUINT64(&MF_MT_FRAME_RATE, ((fps.max(1) as u64) << 32) | 1)?;
    t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, (1u64 << 32) | 1)?;
    t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
    let _ = t.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32);
    let _ = t.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32);
    let _ = t.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32);
    let _ = t.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32);
    Ok(t)
}

unsafe fn setup(
    a: &IMFActivate,
    manager: &IMFDXGIDeviceManager,
    w: u32,
    h: u32,
    fps: u32,
    kbps: u32,
    hevc: bool,
) -> Result<IMFTransform> {
    let mft: IMFTransform = a.ActivateObject()?;
    let r = (|| -> Result<()> {
        let attrs = mft.GetAttributes()?;
        if attrs.GetUINT32(&MF_TRANSFORM_ASYNC).unwrap_or(0) == 0 {
            bail!("not an asynchronous MFT");
        }
        attrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)?;
        let _ = attrs.SetUINT32(&MF_LOW_LATENCY, 1);
        mft.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, manager.as_raw() as usize)
            .context("encoder rejected the capture device")?;
        let codec: Option<ICodecAPI> = mft.cast().ok();
        if let Some(c) = &codec {
            configure(c, fps, kbps);
        }
        let subtype = if hevc { MFVideoFormat_HEVC } else { MFVideoFormat_H264 };
        let ot = video_type(&subtype, w, h, fps)?;
        ot.SetUINT32(&MF_MT_AVG_BITRATE, kbps.saturating_mul(1000))?;
        let profile = if hevc { eAVEncH265VProfile_Main_420_8.0 } else { eAVEncH264VProfile_High.0 };
        ot.SetUINT32(&MF_MT_MPEG2_PROFILE, profile as u32)?;
        mft.SetOutputType(0, &ot, 0).context("SetOutputType")?;
        let it = video_type(&MFVideoFormat_NV12, w, h, fps)?;
        mft.SetInputType(0, &it, 0).context("SetInputType (NV12)")?;
        if let Some(c) = &codec {
            configure(c, fps, kbps);
        }
        mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
        mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
        Ok(())
    })();
    if let Err(e) = r {
        let _ = a.ShutdownObject();
        return Err(e);
    }
    Ok(mft)
}

impl Encoder {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        device: &ID3D11Device,
        vendor: u32,
        w: u32,
        h: u32,
        fps: u32,
        kbps: u32,
        want_hevc: bool,
        next_id: Arc<AtomicU32>,
        out: Output,
        stats: Arc<EncStats>,
    ) -> Result<Encoder> {
        unsafe {
            let mut token = 0u32;
            let mut manager = None;
            MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
            let manager = manager.ok_or_else(|| anyhow!("no DXGI device manager"))?;
            manager.ResetDevice(device, token)?;
            let vendor_id = format!("VEN_{vendor:04X}");
            let mut errors = Vec::new();
            let codecs: &[bool] = if want_hevc { &[true, false] } else { &[false] };
            for &hevc in codecs {
                let mut list = enum_hw(if hevc { MFVideoFormat_HEVC } else { MFVideoFormat_H264 });
                // The encoder of the GPU that owns the capture device first.
                list.sort_by_key(|a| attr_string(a, &MFT_ENUM_HARDWARE_VENDOR_ID_Attribute) != vendor_id);
                for a in list {
                    let name = attr_string(&a, &MFT_FRIENDLY_NAME_Attribute);
                    match setup(&a, &manager, w, h, fps, kbps, hevc) {
                        Ok(mft) => return Self::start(mft, a, manager, name, w, h, fps, hevc, next_id, out, stats),
                        Err(e) => errors.push(format!("{name}: {e:#}")),
                    }
                }
            }
            if errors.is_empty() {
                bail!("这台电脑没有可用的硬件视频编码器");
            }
            bail!("硬件编码器都无法使用：{}", errors.join("; "))
        }
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn start(
        mft: IMFTransform,
        activate: IMFActivate,
        manager: IMFDXGIDeviceManager,
        name: String,
        w: u32,
        h: u32,
        fps: u32,
        hevc: bool,
        next_id: Arc<AtomicU32>,
        out: Output,
        stats: Arc<EncStats>,
    ) -> Result<Encoder> {
        let info = mft.GetOutputStreamInfo(0)?;
        let provides = (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0) as u32;
        let gen: IMFMediaEventGenerator = mft.cast().context("encoder has no event generator")?;
        let codec = mft.cast::<ICodecAPI>().ok().map(Com);
        let inner = Arc::new(Inner {
            mft: Com(mft),
            codec,
            call: Mutex::new(()),
            credit: Mutex::new(0),
            cv: Condvar::new(),
            provides_samples: info.dwFlags & provides != 0,
            out_bytes: info.cbSize.max(w * h * 3 / 2),
            hevc,
            next_id,
            out,
            frame_dur: AtomicI64::new(10_000_000 / fps.max(1) as i64),
            force_key: AtomicBool::new(true),
            draining: AtomicBool::new(false),
            stop: AtomicBool::new(false),
            last_time: AtomicI64::new(0),
            submits: Mutex::new(VecDeque::new()),
            stats,
        });
        let i2 = inner.clone();
        let gen = Com(gen);
        let (done_tx, events_done) = mpsc::channel::<()>();
        let spawned = std::thread::Builder::new().name("host-enc-events".into()).spawn(move || {
            let _com = crate::win::ComGuard::init();
            event_loop(&i2, &gen);
            // Our references go before Drop is told we are gone, so it releases the last one.
            drop(gen);
            drop(i2);
            drop(done_tx);
        });
        let enc = Encoder {
            inner,
            events_done,
            activate: Com(activate),
            _manager: Com(manager),
            width: w,
            height: h,
            hevc,
            name,
        };
        // On failure the encoder is dropped here, which shuts the MFT down properly.
        spawned.context("encoder thread")?;
        super::log(format!(
            "encoder: {} {} {w}x{h}@{fps}",
            enc.name,
            if hevc { "HEVC" } else { "H.264" }
        ));
        Ok(enc)
    }

    /// Waits until the encoder asks for a frame.
    pub fn wait_ready(&self, d: Duration) -> bool {
        let c = self.inner.credit.lock().unwrap();
        if *c > 0 {
            return true;
        }
        let (c, _) = self.inner.cv.wait_timeout(c, d).unwrap();
        *c > 0
    }

    pub fn request_keyframe(&self) {
        self.inner.force_key.store(true, Relaxed);
    }

    pub fn set_rate(&self, fps: u32, kbps: u32) {
        self.inner.frame_dur.store(10_000_000 / fps.max(1) as i64, Relaxed);
        if let Some(c) = &self.inner.codec {
            unsafe {
                let _ = c.SetValue(&CODECAPI_AVEncCommonMeanBitRate, &VARIANT::from(kbps.saturating_mul(1000)));
            }
        }
    }

    pub fn submit(&self, tex: &ID3D11Texture2D, capture_us: u64) -> Result<()> {
        let inner = &self.inner;
        unsafe {
            let buf = MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, tex, 0, BOOL(0))?;
            if let Ok(b2) = buf.cast::<IMF2DBuffer>() {
                if let Ok(n) = b2.GetContiguousLength() {
                    let _ = buf.SetCurrentLength(n);
                }
            }
            let s = MFCreateSample()?;
            s.AddBuffer(&buf)?;
            // Sample time carries the capture time (100 ns units) through the encoder; keep it increasing.
            let mut t = capture_us as i64 * 10;
            let last = inner.last_time.load(Relaxed);
            if t <= last {
                t = last + 1;
            }
            inner.last_time.store(t, Relaxed);
            s.SetSampleTime(t)?;
            s.SetSampleDuration(inner.frame_dur.load(Relaxed))?;
            if inner.force_key.swap(false, Relaxed) {
                if let Some(c) = &inner.codec {
                    let _ = c.SetValue(&CODECAPI_AVEncVideoForceKeyFrame, &VARIANT::from(1u32));
                }
            }
            {
                let mut c = inner.credit.lock().unwrap();
                if *c == 0 {
                    bail!("encoder did not ask for input");
                }
                *c -= 1;
            }
            {
                let mut q = inner.submits.lock().unwrap();
                q.push_back((t, now_us()));
                if q.len() > 32 {
                    q.pop_front();
                }
            }
            let _g = inner.call.lock().unwrap();
            if debug() {
                super::log(format!("enc submit t={t} at {}", now_us()));
            }
            inner.mft.ProcessInput(0, &s, 0).context("encoder ProcessInput")
        }
    }
}

impl Encoder {
    /// Waits until the event thread has exited (Disconnected) or `d` passes.
    fn wait_events_done(&self, d: Duration) -> bool {
        matches!(self.events_done.recv_timeout(d), Err(RecvTimeoutError::Disconnected))
    }
}

/// Tears the asynchronous MFT down in the order Media Foundation asks for: drain (the MFT
/// finishes the frames it holds and says METransformDrainComplete), end streaming, shut it down
/// (event queue and hardware session), and release it only after the event thread is gone.
/// Releasing it with work still queued crashes the NVIDIA encoder on its work-queue thread
/// (heap corruption in nvEncMFThevcx.dll), which killed the host when switching displays.
impl Drop for Encoder {
    fn drop(&mut self) {
        let t0 = Instant::now();
        let inner = &self.inner;
        inner.draining.store(true, Relaxed);
        inner.cv.notify_all();
        unsafe {
            let drain = {
                let _g = inner.call.lock().unwrap();
                let _ = inner.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
                inner.mft.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0)
            };
            // The event thread pulls what is left and exits on METransformDrainComplete.
            let drained = drain.is_ok() && self.wait_events_done(Duration::from_millis(500));
            inner.stop.store(true, Relaxed);
            {
                let _g = inner.call.lock().unwrap();
                let _ = inner.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
            }
            // Shuts the event queue down too: a GetEvent still waiting returns MF_E_SHUTDOWN.
            if let Ok(s) = inner.mft.cast::<IMFShutdown>() {
                let _ = s.Shutdown();
            }
            let exited = drained || self.wait_events_done(Duration::from_secs(2));
            let _ = self.activate.ShutdownObject();
            let ms = t0.elapsed().as_millis();
            if !drained || !exited || ms > 200 {
                super::log(format!(
                    "encoder closed in {ms} ms (drain {}, event thread {})",
                    match drain {
                        Ok(()) if drained => "done".to_string(),
                        Ok(()) => "timed out".to_string(),
                        Err(e) => format!("refused: {e}"),
                    },
                    if exited { "exited" } else { "still running" }
                ));
            }
        }
    }
}

fn event_loop(inner: &Inner, gen: &IMFMediaEventGenerator) {
    loop {
        let ev = match unsafe { gen.GetEvent(MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS(0)) } {
            Ok(e) => e,
            Err(_) => break,
        };
        if inner.stop.load(Relaxed) {
            break;
        }
        let ty = unsafe { ev.GetType() }.unwrap_or(0);
        if debug() {
            super::log(format!("enc event {ty} at {}", now_us()));
        }
        if ty == METransformNeedInput.0 as u32 {
            if !inner.draining.load(Relaxed) {
                *inner.credit.lock().unwrap() += 1;
                inner.cv.notify_all();
            }
        } else if ty == METransformHaveOutput.0 as u32 {
            if let Err(e) = unsafe { inner.pull() } {
                if !inner.draining.load(Relaxed) {
                    super::log(format!("encoder output: {e:#}"));
                }
            }
        } else if ty == METransformDrainComplete.0 as u32 {
            break;
        }
    }
}

/// NAL unit types in an Annex-B access unit.
fn nal_types(d: &[u8], hevc: bool) -> impl Iterator<Item = u8> + '_ {
    let mut i = 0usize;
    std::iter::from_fn(move || {
        while i + 3 < d.len() {
            if d[i] == 0 && d[i + 1] == 0 && d[i + 2] == 1 {
                let b = d[i + 3];
                i += 3;
                return Some(if hevc { (b >> 1) & 0x3F } else { b & 0x1F });
            }
            i += 1;
        }
        None
    })
}

impl Inner {
    unsafe fn pull(&self) -> Result<()> {
        let sample = if self.provides_samples {
            None
        } else {
            let s = MFCreateSample()?;
            s.AddBuffer(&MFCreateMemoryBuffer(self.out_bytes)?)?;
            Some(s)
        };
        let mut out = [MFT_OUTPUT_DATA_BUFFER {
            dwStreamID: 0,
            pSample: ManuallyDrop::new(sample),
            dwStatus: 0,
            pEvents: ManuallyDrop::new(None),
        }];
        let mut status = 0u32;
        let r = {
            let _g = self.call.lock().unwrap();
            self.mft.ProcessOutput(0, &mut out, &mut status)
        };
        let sample = ManuallyDrop::take(&mut out[0].pSample);
        drop(ManuallyDrop::take(&mut out[0].pEvents));
        match r {
            Ok(()) => {}
            Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(()),
            Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                let t = self.mft.GetOutputAvailableType(0, 0)?;
                self.mft.SetOutputType(0, &t, 0)?;
                return Ok(());
            }
            Err(e) => return Err(e).context("ProcessOutput"),
        }
        let Some(s) = sample else { return Ok(()) };
        if self.draining.load(Relaxed) {
            return Ok(()); // the session moved on: no frame ids for what the old encoder held
        }
        let t = s.GetSampleTime().unwrap_or(0);
        let buf = s.ConvertToContiguousBuffer()?;
        let mut p: *mut u8 = std::ptr::null_mut();
        let mut len = 0u32;
        buf.Lock(&mut p, None, Some(&mut len))?;
        let mut data = std::slice::from_raw_parts(p, len as usize).to_vec();
        let _ = buf.Unlock();
        if data.is_empty() {
            return Ok(());
        }
        let hevc = self.hevc;
        let key = s.GetUINT32(&MFSampleExtension_CleanPoint).map(|v| v != 0).unwrap_or(false)
            || nal_types(&data, hevc).any(|n| if hevc { (16..=21).contains(&n) } else { n == 5 });
        if key && !nal_types(&data, hevc).any(|n| if hevc { n == 33 } else { n == 7 }) {
            // The client needs the parameter sets in every keyframe.
            if let Ok(ty) = self.mft.GetOutputCurrentType(0) {
                if let Ok(n) = ty.GetBlobSize(&MF_MT_MPEG_SEQUENCE_HEADER) {
                    let mut hdr = vec![0u8; n as usize];
                    if ty.GetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut hdr, None).is_ok() {
                        hdr.extend_from_slice(&data);
                        data = hdr;
                    }
                }
            }
        }
        let done = now_us();
        let submitted = {
            let mut q = self.submits.lock().unwrap();
            while q.front().is_some_and(|(st, _)| *st < t) {
                q.pop_front();
            }
            q.front().filter(|(st, _)| *st == t).map(|(_, us)| *us)
        };
        self.stats.frames.fetch_add(1, Relaxed);
        if key {
            self.stats.keyframes.fetch_add(1, Relaxed);
        }
        if let Some(us) = submitted {
            self.stats.encode_us_sum.fetch_add(done.saturating_sub(us), Relaxed);
        }
        let id = self.next_id.fetch_add(1, Relaxed);
        (self.out)(Encoded { data, key, capture_us: (t / 10).max(0) as u64, id });
        Ok(())
    }
}
