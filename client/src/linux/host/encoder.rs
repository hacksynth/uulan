//! Linux host H.264 / HEVC hardware-first encoder backed by runtime-loaded GStreamer 1.0.
//!
//! Probes NVENC -> VA-API -> x264/x265/OpenH264 in order and falls through automatically if
//! a hardware plugin is installed without matching GPU/driver support.

use crate::linux::gst::{self, EncoderSpec, Pipeline};
use crate::net::now_us;
use anyhow::{bail, Result};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::Arc;
use std::thread::JoinHandle;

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
    spec: EncoderSpec,
    pipeline: Arc<Pipeline>,
    stop: Arc<AtomicBool>,
    pull_thread: Option<JoinHandle<()>>,
    frame_index: AtomicU64,
}

impl Encoder {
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
                let scale = if src_w != out_w || src_h != out_h {
                    format!("! videoscale ! video/x-raw,width={out_w},height={out_h} ")
                } else {
                    String::new()
                };
                // NV12 works best for VA-API / NVENC; videoconvert negotiates I420 automatically for x264/x265.
                let desc = format!(
                    "appsrc name=src is-live=true do-timestamp=false format=time block=false \
                     caps=\"video/x-raw,format=BGRx,width={src_w},height={src_h},framerate={fps}/1\" \
                     {scale}! videoconvert ! {enc_str} ! {parser} config-interval=-1 ! {out_caps} ! \
                     appsink name=sink sync=false drop=false max-buffers=4 emit-signals=false"
                );
                match Pipeline::start(&desc, Some("src"), Some("sink"), Some("enc")) {
                    Ok(p) => {
                        let pipeline = Arc::new(p);
                        let stop = Arc::new(AtomicBool::new(false));
                        let (p2, s2) = (pipeline.clone(), stop.clone());
                        let pull_thread = std::thread::Builder::new()
                            .name("linux-enc-out".into())
                            .spawn(move || pull_loop(p2, s2, next_id, out, stats))
                            .ok();
                        return Ok(Encoder {
                            hevc,
                            name: spec.label.to_string(),
                            spec,
                            pipeline,
                            stop,
                            pull_thread,
                            frame_index: AtomicU64::new(0),
                        });
                    }
                    Err(e) => errors.push(format!("{}: {e:#}", spec.element)),
                }
            }
        }
        bail!(
            "没有可用的 Linux 视频编码器（请安装 gst-plugins-bad / gst-plugins-ugly / gst-plugin-va / gstreamer-vaapi）。详情：{}",
            errors.join("; ")
        )
    }

    pub fn submit(&self, bgrx: &[u8], capture_us: u64) -> Result<()> {
        let src = self.pipeline.appsrc.unwrap();
        // Carry capture_us in PTS (ns = us * 1000) so the pull thread measures exact encode time.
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
        let capture_us = if sample.pts_ns != gst::GST_CLOCK_TIME_NONE {
            sample.pts_ns / 1000
        } else {
            now_us()
        };
        let enc_us = now_us().saturating_sub(capture_us);
        stats.frames.fetch_add(1, Relaxed);
        stats.encode_us_sum.fetch_add(enc_us, Relaxed);
        if sample.is_key {
            stats.keyframes.fetch_add(1, Relaxed);
        }
        out(Encoded { id, key: sample.is_key, capture_us, data: sample.data });
    }
}
