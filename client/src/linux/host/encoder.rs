//! Linux host H.264 / HEVC hardware-first encoder backed by runtime-loaded GStreamer 1.0.
//!
//! Supports two zero-bloat paths:
//! 1. `Encoder::new(...)` (X11 appsrc): accepts BGRx frames, scales/converts on GPU via `vapostproc`
//!    (when VA-API is active) or multithreaded CPU `videoscale`/`videoconvert`, and encodes with
//!    NVENC -> VA-API -> x264/x265/OpenH264.
//! 2. `Encoder::new_wayland_direct(...)` (Wayland PipeWire zero-copy): merges `pipewiresrc` +
//!    GPU `vapostproc` (DMA-BUF -> VAMemory NV12 scaling) + VA-API/NVENC/SW encoding in ONE
//!    pipeline so 4K frames never copy through CPU RAM or Rust!

use super::portal::PortalSession;
use crate::linux::gst::{self, EncoderSpec, Pipeline};
use crate::net::now_us;
use anyhow::{bail, Result};
use std::os::fd::{AsFd, AsRawFd};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::Arc;
use std::thread::JoinHandle;
use zbus::zvariant::OwnedFd;

#[derive(Default)]
pub struct EncStats {
    pub frames: AtomicU64,
    pub encode_us_sum: AtomicU64,
    pub keyframes: AtomicU64,
}

pub struct Encoded {
    pub id: u32,
    pub key: bool,
    pub capture_us: u64,
    pub data: Vec<u8>,
}

pub type Output = Arc<dyn Fn(Encoded) + Send + Sync>;

pub struct Encoder {
    pub hevc: bool,
    pub name: String,
    pub zero_copy: bool,
    spec: EncoderSpec,
    // Dropped in declaration order: pull_thread stops & joins first, then pipeline goes NULL,
    // then PipeWire FD & portal stay alive until pipeline finishes shutting down.
    stop: Arc<AtomicBool>,
    pull_thread: Option<JoinHandle<()>>,
    pipeline: Arc<Pipeline>,
    _pw_fd: Option<OwnedFd>,
    _portal: Option<Arc<PortalSession>>,
    frame_index: AtomicU64,
}

impl Encoder {
    /// X11 appsrc encoder: accepts BGRx frames at `(src_w, src_h)` and outputs `(out_w, out_h)`.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        src_w: u32,
        src_h: u32,
        out_w: u32,
        out_h: u32,
        fps: u32,
        kbps: u32,
        want_hevc: bool,
        next_id: Arc<AtomicU32>,
        out: Output,
        stats: Arc<EncStats>,
    ) -> Result<Self> {
        let a = gst::api()?;
        let has_vapost = a.has_element("vapostproc");
        let mut errors = Vec::new();
        let codecs = if want_hevc { [true, false] } else { [false, true] };

        for hevc in codecs {
            let parser = if hevc { "h265parse" } else { "h264parse" };
            let out_caps = if hevc {
                "video/x-h265,stream-format=byte-stream,alignment=au"
            } else {
                "video/x-h264,stream-format=byte-stream,alignment=au"
            };
            if !a.has_element(parser) {
                errors.push(format!("{parser} missing"));
                continue;
            }
            for &spec in gst::encoder_candidates(hevc) {
                if !a.has_element(spec.element) {
                    continue;
                }
                let enc_str = gst::encoder_element_desc(spec, kbps);
                let is_va = matches!(spec.element, "vah264enc" | "vah265enc");
                let mut conv_variants: Vec<String> = Vec::new();
                if is_va && has_vapost {
                    conv_variants.push(format!(
                        "vapostproc ! video/x-raw(memory:VAMemory),format=NV12,width={out_w},height={out_h}"
                    ));
                    conv_variants.push(format!("vapostproc ! video/x-raw,format=NV12,width={out_w},height={out_h}"));
                }
                if src_w != out_w || src_h != out_h {
                    conv_variants.push(format!(
                        "videoscale method=0 n-threads=4 ! video/x-raw,width={out_w},height={out_h} ! videoconvert n-threads=4"
                    ));
                } else {
                    conv_variants.push("videoconvert n-threads=4".into());
                }

                for conv in conv_variants {
                    let desc = format!(
                        "appsrc name=src is-live=true do-timestamp=false format=time block=false \
                         caps=\"video/x-raw,format=BGRx,width={src_w},height={src_h},framerate={fps}/1\" \
                         ! queue max-size-buffers=2 leaky=downstream ! {conv} ! {enc_str} \
                         ! {parser} config-interval=-1 ! {out_caps} \
                         ! appsink name=sink sync=false drop=false max-buffers=2 emit-signals=false"
                    );
                    match Pipeline::start(&desc, Some("src"), Some("sink"), Some("enc")) {
                        Ok(p) => {
                            return Ok(Self::spawn(p, hevc, spec, false, None, None, next_id, out, stats));
                        }
                        Err(e) => errors.push(format!("{}: {e:#}", spec.element)),
                    }
                }
            }
        }
        bail!(
            "没有可用的 Linux 视频编码器（请安装 gst-plugins-bad / gst-plugins-ugly / gst-plugin-va）。详情：{}",
            errors.join("; ")
        )
    }

    /// Wayland PipeWire direct zero-copy pipeline:
    /// `pipewiresrc (DMA-BUF) -> vapostproc (GPU scale + NV12) -> VA-API/NVENC/SW -> appsink`.
    #[allow(clippy::too_many_arguments)]
    pub fn new_wayland_direct(
        portal: Arc<PortalSession>,
        out_w: u32,
        out_h: u32,
        fps: u32,
        kbps: u32,
        want_hevc: bool,
        next_id: Arc<AtomicU32>,
        out: Output,
        stats: Arc<EncStats>,
    ) -> Result<Self> {
        let a = gst::api()?;
        if !a.has_element("pipewiresrc") {
            bail!("缺少 GStreamer 插件 pipewiresrc（请安装 gst-plugin-pipewire）");
        }
        let has_vapost = a.has_element("vapostproc");
        let node_id = portal.node_id;

        let mut errors = Vec::new();
        let codecs = if want_hevc { [true, false] } else { [false, true] };

        for hevc in codecs {
            let parser = if hevc { "h265parse" } else { "h264parse" };
            let out_caps = if hevc {
                "video/x-h265,stream-format=byte-stream,alignment=au"
            } else {
                "video/x-h264,stream-format=byte-stream,alignment=au"
            };
            if !a.has_element(parser) {
                errors.push(format!("{parser} missing"));
                continue;
            }
            for &spec in gst::encoder_candidates(hevc) {
                if !a.has_element(spec.element) {
                    continue;
                }
                let enc_str = gst::encoder_element_desc(spec, kbps);
                let is_va = matches!(spec.element, "vah264enc" | "vah265enc");
                let mut variants: Vec<(String, bool)> = Vec::new();
                if is_va && has_vapost {
                    // Pure GPU DMA-BUF -> VAMemory zero-copy scaling & color conversion.
                    variants.push((
                        format!("vapostproc ! video/x-raw(memory:VAMemory),format=NV12,width={out_w},height={out_h}"),
                        true,
                    ));
                    variants.push((
                        format!("vapostproc ! video/x-raw,format=NV12,width={out_w},height={out_h}"),
                        true,
                    ));
                }
                variants.push((
                    format!(
                        "videoconvert n-threads=4 ! videoscale method=0 n-threads=4 ! video/x-raw,width={out_w},height={out_h}"
                    ),
                    false,
                ));

                for (conv, zero_copy) in variants {
                    let pw_fd = portal.open_pipewire_remote()?;
                    let fd_num = pw_fd.as_fd().as_raw_fd();
                    let rate_cap = if fps > 0 && fps < 144 && a.has_element("videorate") {
                        format!("! videorate drop-only=true max-rate={fps} ")
                    } else {
                        String::new()
                    };
                    let desc = format!(
                        "pipewiresrc name=pwsrc fd={fd_num} path={node_id} do-timestamp=true always-copy=false keepalive-time=200 \
                         ! queue max-size-buffers=2 leaky=downstream {rate_cap}! {conv} ! {enc_str} \
                         ! {parser} config-interval=-1 ! {out_caps} \
                         ! appsink name=sink sync=false drop=false max-buffers=2 emit-signals=false"
                    );
                    match Pipeline::start(&desc, None, Some("sink"), Some("enc")) {
                        Ok(p) => {
                            return Ok(Self::spawn(
                                p,
                                hevc,
                                spec,
                                zero_copy,
                                Some(pw_fd),
                                Some(portal),
                                next_id,
                                out,
                                stats,
                            ));
                        }
                        Err(e) => errors.push(format!("{}: {e:#}", spec.element)),
                    }
                }
            }
        }
        bail!(
            "无法启动 Wayland PipeWire 硬件编码流水线。详情：{}",
            errors.join("; ")
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn spawn(
        p: Pipeline,
        hevc: bool,
        spec: EncoderSpec,
        zero_copy: bool,
        pw_fd: Option<OwnedFd>,
        portal: Option<Arc<PortalSession>>,
        next_id: Arc<AtomicU32>,
        out: Output,
        stats: Arc<EncStats>,
    ) -> Self {
        let pipeline = Arc::new(p);
        let stop = Arc::new(AtomicBool::new(false));
        let (p2, s2) = (pipeline.clone(), stop.clone());
        let is_appsrc = pipeline.appsrc.is_some();
        let pull_thread = std::thread::Builder::new()
            .name("linux-enc-out".into())
            .spawn(move || pull_loop(p2, s2, is_appsrc, next_id, out, stats))
            .ok();
        Encoder {
            hevc,
            name: spec.label.to_string(),
            zero_copy,
            spec,
            stop,
            pull_thread,
            pipeline,
            _pw_fd: pw_fd,
            _portal: portal,
            frame_index: AtomicU64::new(0),
        }
    }

    pub fn submit(&self, bgrx: &[u8], capture_us: u64) -> Result<()> {
        let Some(src) = self.pipeline.appsrc else {
            return Ok(());
        };
        let pts_ns = capture_us.saturating_mul(1000);
        let idx = self.frame_index.fetch_add(1, Relaxed);
        if idx == 0 {
            self.request_keyframe();
        }
        self.pipeline.api().push_bytes(src, bgrx, pts_ns)
    }

    pub fn request_keyframe(&self) {
        if let Some(src) = self.pipeline.appsrc {
            self.pipeline.api().force_keyframe(src);
        } else if let Some(sink) = self.pipeline.appsink {
            self.pipeline.api().force_keyframe_upstream(sink);
        }
    }

    pub fn set_rate(&self, _fps: u32, kbps: u32) {
        if let Some(enc) = self.pipeline.extra {
            let kb = if self.spec.element == "x265enc" {
                kbps.clamp(2_000, 102_400)
            } else {
                kbps.clamp(2_000, 400_000)
            };
            let v = if self.spec.bitrate_in_bps { kb.saturating_mul(1000) } else { kb };
            self.pipeline.api().set_u32_prop(enc, "bitrate", v);
        }
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        self.stop.store(true, Relaxed);
        if let Some(t) = self.pull_thread.take() {
            let _ = t.join();
        }
    }
}

fn pull_loop(
    pipeline: Arc<Pipeline>,
    stop: Arc<AtomicBool>,
    pts_is_capture_us: bool,
    next_id: Arc<AtomicU32>,
    out: Output,
    stats: Arc<EncStats>,
) {
    let sink = pipeline.appsink.unwrap();
    let api = pipeline.api();
    while !stop.load(Relaxed) {
        let Some(sample) = api.pull_sample(sink, 20_000_000) else {
            continue;
        };
        if sample.data.is_empty() {
            continue;
        }
        let id = next_id.fetch_add(1, Relaxed);
        let now = now_us();
        let (capture_us, enc_us) = if pts_is_capture_us && sample.pts_ns != gst::GST_CLOCK_TIME_NONE {
            let c = sample.pts_ns / 1000;
            (c, now.saturating_sub(c))
        } else {
            (now, 0)
        };
        stats.frames.fetch_add(1, Relaxed);
        stats.encode_us_sum.fetch_add(enc_us, Relaxed);
        if sample.is_key {
            stats.keyframes.fetch_add(1, Relaxed);
        }
        out(Encoded { id, key: sample.is_key, capture_us, data: sample.data });
    }
}
