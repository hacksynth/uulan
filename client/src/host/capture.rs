//! Screen capture with DXGI Desktop Duplication, plus GPU colour conversion and scaling to NV12
//! (BT.709 limited range) for the hardware encoder. Nothing leaves the GPU.
//!
//! The D3D11 device is created on the adapter that drives the monitor: on hybrid laptops
//! duplicating an output of the other GPU fails with DXGI_ERROR_UNSUPPORTED.

use super::displays::{self, Display};
use crate::net::now_us;
use anyhow::{anyhow, Context, Result};
use std::mem::ManuallyDrop;
use std::time::{Duration, Instant};
use windows::core::Interface;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};

/// NV12 surfaces handed to the encoder in turn (an async encoder may still read the previous ones).
const RING: usize = 6;

struct Shared<T>(T);
unsafe impl<T> Send for Shared<T> {}

/// The D3D11 device of the last adapter captured from, kept between sessions: creating one
/// costs 100-200 ms (and the first encoder on a fresh device takes twice as long to open), which
/// made every display switch slow. Sessions use it one at a time (see session::PipelineGate).
static DEVICE: std::sync::Mutex<Option<(i64, Shared<(ID3D11Device, ID3D11DeviceContext)>)>> =
    std::sync::Mutex::new(None);

/// The cached device for `luid` if it is still alive, else a new one. True when reused.
unsafe fn device_for(adapter: &IDXGIAdapter1, luid: i64) -> Result<(ID3D11Device, ID3D11DeviceContext, bool)> {
    let mut cache = DEVICE.lock().unwrap();
    if let Some((k, Shared((d, c)))) = cache.as_ref() {
        // A removed device (driver update or reset, TDR) cannot be used again.
        if *k == luid && d.GetDeviceRemovedReason().is_ok() {
            c.ClearState();
            return Ok((d.clone(), c.clone(), true));
        }
    }
    *cache = None;
    let mut device = None;
    let mut ctx = None;
    let levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0];
    D3D11CreateDevice(
        adapter,
        D3D_DRIVER_TYPE_UNKNOWN,
        None,
        D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
        Some(&levels),
        D3D11_SDK_VERSION,
        Some(&mut device),
        None,
        Some(&mut ctx),
    )
    .context("D3D11CreateDevice on the display's adapter")?;
    let device: ID3D11Device = device.ok_or_else(|| anyhow!("no D3D11 device"))?;
    let ctx = ctx.ok_or_else(|| anyhow!("no D3D11 context"))?;
    // The encoder uses the device from Media Foundation's own threads.
    if let Ok(mt) = device.cast::<ID3D11Multithread>() {
        let _ = mt.SetMultithreadProtected(true);
    }
    *cache = Some((luid, Shared((device.clone(), ctx.clone()))));
    Ok((device, ctx, false))
}

struct Vp {
    _en: ID3D11VideoProcessorEnumerator,
    vp: ID3D11VideoProcessor,
    in_size: (u32, u32),
    out_size: (u32, u32),
    input: ID3D11VideoProcessorInputView,
    outs: Vec<(ID3D11Texture2D, ID3D11VideoProcessorOutputView)>,
    next: usize,
}

pub struct Capture {
    pub device: ID3D11Device,
    ctx: ID3D11DeviceContext,
    vdev: ID3D11VideoDevice,
    vctx: ID3D11VideoContext,
    output: IDXGIOutput1,
    dup: Option<IDXGIOutputDuplication>,
    retry_at: Option<Instant>,
    rotation: DXGI_MODE_ROTATION,
    /// Our copy of the newest desktop image (the duplication surface must be released quickly).
    src: Option<(ID3D11Texture2D, u32, u32)>,
    vp: Option<Vp>,
    pub vendor: u32,
    pub adapter: String,
    /// Desktop size of the monitor (rotated, physical pixels).
    pub native: (u32, u32),
    qpc_freq: i64,
    lost_logged: bool,
    /// For the log: how setup went ("device reused, duplication 40 ms").
    pub setup: String,
}

impl Capture {
    pub fn new(d: &Display) -> Result<Capture> {
        unsafe {
            let t0 = Instant::now();
            let (adapter, output) = displays::open(d).ok_or_else(|| anyhow!("显示器 {} 已断开", d.name))?;
            let desc = adapter.GetDesc1()?;
            let luid = ((desc.AdapterLuid.HighPart as i64) << 32) | desc.AdapterLuid.LowPart as i64;
            let (device, ctx, reused) = device_for(&adapter, luid)?;
            let t1 = Instant::now();
            let vdev: ID3D11VideoDevice = device.cast().context("no D3D11 video device")?;
            let vctx: ID3D11VideoContext = ctx.cast()?;
            let mut freq = 0i64;
            let _ = QueryPerformanceFrequency(&mut freq);
            let od = output.GetDesc()?;
            let r = od.DesktopCoordinates;
            let mut c = Capture {
                device,
                ctx,
                vdev,
                vctx,
                output,
                dup: None,
                retry_at: None,
                rotation: DXGI_MODE_ROTATION_IDENTITY,
                src: None,
                vp: None,
                vendor: desc.VendorId,
                adapter: String::from_utf16_lossy(&desc.Description).trim_end_matches('\0').to_string(),
                native: ((r.right - r.left) as u32, (r.bottom - r.top) as u32),
                qpc_freq: freq.max(1),
                lost_logged: false,
                setup: String::new(),
            };
            c.duplicate().context("Desktop Duplication")?;
            c.setup = format!(
                "device {} {} ms, duplication {} ms",
                if reused { "reused" } else { "created" },
                (t1 - t0).as_millis(),
                t1.elapsed().as_millis()
            );
            Ok(c)
        }
    }

    unsafe fn duplicate(&mut self) -> Result<()> {
        self.dup = None;
        let dup = match self.output.cast::<IDXGIOutput5>() {
            Ok(o5) => o5
                .DuplicateOutput1(&self.device, 0, &[DXGI_FORMAT_B8G8R8A8_UNORM])
                .or_else(|_| self.output.DuplicateOutput(&self.device)),
            Err(_) => self.output.DuplicateOutput(&self.device),
        }?;
        let desc = dup.GetDesc();
        self.rotation = desc.Rotation;
        if let Ok(od) = self.output.GetDesc() {
            let r = od.DesktopCoordinates;
            self.native = ((r.right - r.left) as u32, (r.bottom - r.top) as u32);
        }
        self.dup = Some(dup);
        Ok(())
    }

    /// Waits up to `timeout_ms` for a new desktop image. Some(capture time) when one was copied.
    pub fn acquire(&mut self, timeout_ms: u32) -> Result<Option<u64>> {
        unsafe {
            if self.dup.is_none() {
                // Lost (mode change, UAC / lock screen, exclusive fullscreen): retry every 250 ms.
                if self.retry_at.is_some_and(|t| Instant::now() < t) {
                    std::thread::sleep(Duration::from_millis(timeout_ms.min(20) as u64));
                    return Ok(None);
                }
                if let Err(e) = self.duplicate() {
                    if !self.lost_logged {
                        super::log(format!("capture unavailable, retrying: {e}"));
                        self.lost_logged = true;
                    }
                    self.retry_at = Some(Instant::now() + Duration::from_millis(250));
                    return Ok(None);
                }
                super::log("capture resumed");
                self.lost_logged = false;
            }
            let dup = self.dup.clone().unwrap();
            let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut res: Option<IDXGIResource> = None;
            // Poll instead of blocking: AcquireNextFrame holds the device lock while it waits,
            // which stalls the encoder (it shares this device) until a new frame shows up.
            let deadline = Instant::now() + Duration::from_millis(timeout_ms as u64);
            let ar = loop {
                match dup.AcquireNextFrame(0, &mut info, &mut res) {
                    Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => {
                        let now = Instant::now();
                        if now >= deadline {
                            break Err(e);
                        }
                        std::thread::sleep((deadline - now).min(Duration::from_millis(1)));
                    }
                    r => break r,
                }
            };
            if let Err(e) = ar {
                if e.code() == DXGI_ERROR_WAIT_TIMEOUT {
                    return Ok(None);
                }
                super::log(format!("capture lost: {e}"));
                self.dup = None;
                self.lost_logged = true;
                return Ok(None);
            }
            let r = self.copy_frame(&info, res);
            let _ = dup.ReleaseFrame();
            r
        }
    }

    unsafe fn copy_frame(&mut self, info: &DXGI_OUTDUPL_FRAME_INFO, res: Option<IDXGIResource>) -> Result<Option<u64>> {
        // Pointer-only updates carry no new image.
        if info.LastPresentTime == 0 {
            return Ok(None);
        }
        let tex: ID3D11Texture2D = res.ok_or_else(|| anyhow!("no desktop surface"))?.cast()?;
        let mut d = D3D11_TEXTURE2D_DESC::default();
        tex.GetDesc(&mut d);
        if self.src.as_ref().map(|s| (s.1, s.2)) != Some((d.Width, d.Height)) {
            self.vp = None;
            let desc = D3D11_TEXTURE2D_DESC {
                Width: d.Width,
                Height: d.Height,
                MipLevels: 1,
                ArraySize: 1,
                Format: d.Format,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let mut t = None;
            self.device.CreateTexture2D(&desc, None, Some(&mut t)).context("capture copy texture")?;
            self.src = Some((t.unwrap(), d.Width, d.Height));
        }
        self.ctx.CopyResource(&self.src.as_ref().unwrap().0, &tex);
        let mut now = 0i64;
        let _ = QueryPerformanceCounter(&mut now);
        let age_us = ((now - info.LastPresentTime).max(0) as i128 * 1_000_000 / self.qpc_freq as i128) as u64;
        Ok(Some(now_us().saturating_sub(age_us.min(100_000))))
    }

    pub fn has_image(&self) -> bool {
        self.src.is_some()
    }

    /// Converts the newest desktop image to an NV12 surface of `w`×`h` for the encoder.
    pub fn convert(&mut self, w: u32, h: u32) -> Result<ID3D11Texture2D> {
        unsafe {
            let (sw, sh) = self.src.as_ref().map(|s| (s.1, s.2)).ok_or_else(|| anyhow!("no desktop image yet"))?;
            if self.vp.as_ref().map(|v| (v.in_size, v.out_size)) != Some(((sw, sh), (w, h))) {
                self.vp = None;
                self.vp = Some(self.make_vp((sw, sh), (w, h))?);
            }
            let vp = self.vp.as_mut().unwrap();
            let (tex, view) = vp.outs[vp.next].clone();
            vp.next = (vp.next + 1) % vp.outs.len();
            let mut stream = D3D11_VIDEO_PROCESSOR_STREAM {
                Enable: true.into(),
                OutputIndex: 0,
                InputFrameOrField: 0,
                PastFrames: 0,
                FutureFrames: 0,
                ppPastSurfaces: std::ptr::null_mut(),
                pInputSurface: ManuallyDrop::new(Some(vp.input.clone())),
                ppFutureSurfaces: std::ptr::null_mut(),
                ppPastSurfacesRight: std::ptr::null_mut(),
                pInputSurfaceRight: ManuallyDrop::new(None),
                ppFutureSurfacesRight: std::ptr::null_mut(),
            };
            let r = self.vctx.VideoProcessorBlt(&vp.vp, &view, 0, std::slice::from_ref(&stream));
            ManuallyDrop::drop(&mut stream.pInputSurface);
            r.context("VideoProcessorBlt")?;
            // The encoder reads this surface from its own context: submit our copy + conversion
            // now, or they sit in the immediate context until something else flushes it.
            self.ctx.Flush();
            Ok(tex)
        }
    }

    unsafe fn make_vp(&self, in_size: (u32, u32), out_size: (u32, u32)) -> Result<Vp> {
        let desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputFrameRate: DXGI_RATIONAL { Numerator: 60, Denominator: 1 },
            InputWidth: in_size.0,
            InputHeight: in_size.1,
            OutputFrameRate: DXGI_RATIONAL { Numerator: 60, Denominator: 1 },
            OutputWidth: out_size.0,
            OutputHeight: out_size.1,
            Usage: D3D11_VIDEO_USAGE_OPTIMAL_QUALITY,
        };
        let en = self.vdev.CreateVideoProcessorEnumerator(&desc).context("CreateVideoProcessorEnumerator")?;
        let vp = self.vdev.CreateVideoProcessor(&en, 0).context("CreateVideoProcessor")?;

        let ivd = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
            FourCC: 0,
            ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_VPIV { MipSlice: 0, ArraySlice: 0 } },
        };
        let mut input = None;
        self.vdev
            .CreateVideoProcessorInputView(&self.src.as_ref().unwrap().0, &en, &ivd, Some(&mut input))
            .context("CreateVideoProcessorInputView")?;

        let mut outs = Vec::with_capacity(RING);
        let ovd = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
            ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 } },
        };
        for _ in 0..RING {
            let mut td = D3D11_TEXTURE2D_DESC {
                Width: out_size.0,
                Height: out_size.1,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_NV12,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_VIDEO_ENCODER.0) as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let mut t = None;
            if self.device.CreateTexture2D(&td, None, Some(&mut t)).is_err() {
                td.BindFlags = D3D11_BIND_RENDER_TARGET.0 as u32;
                self.device.CreateTexture2D(&td, None, Some(&mut t)).context("NV12 texture")?;
            }
            let t = t.unwrap();
            let mut view = None;
            self.vdev
                .CreateVideoProcessorOutputView(&t, &en, &ovd, Some(&mut view))
                .context("CreateVideoProcessorOutputView (NV12)")?;
            outs.push((t, view.unwrap()));
        }

        let v = &self.vctx;
        v.VideoProcessorSetStreamFrameFormat(&vp, 0, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE);
        v.VideoProcessorSetStreamAutoProcessingMode(&vp, 0, false);
        if let Ok(v1) = v.cast::<ID3D11VideoContext1>() {
            v1.VideoProcessorSetStreamColorSpace1(&vp, 0, DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709);
            v1.VideoProcessorSetOutputColorSpace1(&vp, DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709);
        } else {
            // Input: full-range RGB. Output: YCbCr_Matrix = BT.709 (bit 2), Nominal_Range = 16-235 (bits 4-5 = 1).
            let stream = D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: 0 };
            let output = D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: (1 << 2) | (1 << 4) };
            v.VideoProcessorSetStreamColorSpace(&vp, 0, &stream);
            v.VideoProcessorSetOutputColorSpace(&vp, &output);
        }
        let src = RECT { left: 0, top: 0, right: in_size.0 as i32, bottom: in_size.1 as i32 };
        let dst = RECT { left: 0, top: 0, right: out_size.0 as i32, bottom: out_size.1 as i32 };
        v.VideoProcessorSetStreamSourceRect(&vp, 0, true, Some(&src));
        v.VideoProcessorSetStreamDestRect(&vp, 0, true, Some(&dst));
        v.VideoProcessorSetOutputTargetRect(&vp, false, None);
        // Desktop Duplication hands out the unrotated scan-out image of a rotated monitor.
        let rot = match self.rotation {
            DXGI_MODE_ROTATION_ROTATE90 => Some(D3D11_VIDEO_PROCESSOR_ROTATION_90),
            DXGI_MODE_ROTATION_ROTATE180 => Some(D3D11_VIDEO_PROCESSOR_ROTATION_180),
            DXGI_MODE_ROTATION_ROTATE270 => Some(D3D11_VIDEO_PROCESSOR_ROTATION_270),
            _ => None,
        };
        if let Some(r) = rot {
            v.VideoProcessorSetStreamRotation(&vp, 0, true, r);
        }
        Ok(Vp { _en: en, vp, in_size, out_size, input: input.unwrap(), outs, next: 0 })
    }
}
