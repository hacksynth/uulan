//! Linux viewer H.264 / HEVC hardware-first decoder backed by runtime-loaded GStreamer 1.0.

use crate::linux::gst::{self, Pipeline};
use crate::net::{now_us, Frame};
use anyhow::{bail, Result};

pub struct DecodedFrame {
    pub width: u32,
    pub height: u32,
    pub bgrx: Vec<u8>,
    pub capture_us: Option<u64>,
    pub decode_us: u64,
}

pub struct Decoder {
    pub name: String,
    pub hevc: bool,
    pipeline: Pipeline,
    waiting_key: bool,
}

impl Decoder {
    pub fn new(hevc: bool) -> Result<Self> {
        let a = gst::api()?;
        let parser = if hevc { "h265parse" } else { "h264parse" };
        let caps = if hevc {
            "video/x-h265,stream-format=byte-stream,alignment=au"
        } else {
            "video/x-h264,stream-format=byte-stream,alignment=au"
        };
        if !a.has_element(parser) {
            bail!("缺少 GStreamer 插件 {parser}（请安装 gst-plugins-bad）");
        }
        let mut errors = Vec::new();
        for &(elem, label) in gst::decoder_candidates(hevc) {
            if !a.has_element(elem) {
                continue;
            }
            let desc = format!(
                "appsrc name=src is-live=true do-timestamp=false format=time block=false caps=\"{caps}\" \
                 ! {parser} ! {elem} ! videoconvert ! video/x-raw,format=BGRx \
                 ! appsink name=sink sync=false drop=true max-buffers=2 emit-signals=false"
            );
            match Pipeline::start(&desc, Some("src"), Some("sink"), None) {
                Ok(pipeline) => {
                    return Ok(Decoder { name: label.to_string(), hevc, pipeline, waiting_key: true });
                }
                Err(e) => errors.push(format!("{elem}: {e:#}")),
            }
        }
        bail!(
            "没有可用的 Linux {} 解码器（请安装 gst-libav / gst-plugins-bad / gst-plugin-va）。详情：{}",
            if hevc { "HEVC" } else { "H.264" },
            errors.join("; ")
        )
    }

    /// Pushes one Annex-B access unit and pulls a decoded BGRx picture if ready.
    pub fn decode(&mut self, frame: &Frame) -> Result<Option<DecodedFrame>> {
        if self.waiting_key {
            if !frame.key {
                return Ok(None);
            }
            self.waiting_key = false;
        }
        let t0 = now_us();
        let src = self.pipeline.appsrc.unwrap();
        let sink = self.pipeline.appsink.unwrap();
        let pts_ns = frame.capture_us.unwrap_or(t0).saturating_mul(1000);
        self.pipeline.api().push_bytes(src, &frame.data, pts_ns)?;

        // Pull with a short timeout so decoding stays zero-buffered and low-latency.
        let sample = self.pipeline.api().pull_sample(sink, 15_000_000);
        let Some(s) = sample else {
            return Ok(None);
        };
        let decode_us = now_us().saturating_sub(t0);
        if s.width == 0 || s.height == 0 || s.data.len() < (s.width as usize * s.height as usize * 4) {
            return Ok(None);
        }
        Ok(Some(DecodedFrame {
            width: s.width,
            height: s.height,
            bgrx: s.data,
            capture_us: frame.capture_us,
            decode_us,
        }))
    }
}
