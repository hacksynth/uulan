//! Captures what this PC plays (WASAPI loopback on the default output) as 48 kHz s16 stereo,
//! in 5 ms packets like the Mac host.

use crate::net::now_us;
use anyhow::{bail, Context, Result};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::Duration;
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_ALL};

const RATE: u32 = 48_000;
/// Frames per packet (5 ms).
const PACKET: usize = 240;

/// `sink(interleaved stereo pcm, capture_us)`.
pub fn run(stop: &AtomicBool, sink: impl Fn(&[i16], u64)) {
    let _com = crate::win::ComGuard::init();
    while !stop.load(Relaxed) {
        if let Err(e) = capture(stop, &sink) {
            super::log(format!("audio capture: {e:#}"));
            for _ in 0..10 {
                if stop.load(Relaxed) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }
}

#[derive(Clone, Copy)]
enum Sample {
    F32,
    I16,
    I32,
}

fn capture(stop: &AtomicBool, sink: &impl Fn(&[i16], u64)) -> Result<()> {
    unsafe {
        let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let dev = en.GetDefaultAudioEndpoint(eRender, eConsole).context("no audio output device")?;
        let client: IAudioClient = dev.Activate(CLSCTX_ALL, None)?;
        let pf = client.GetMixFormat()?;
        let f = *pf;
        let tag = f.wFormatTag;
        let bits = f.wBitsPerSample;
        // WAVE_FORMAT_EXTENSIBLE: the sub-format GUID's first u32 sits at byte 24 (1 = PCM, 3 = float).
        let sub = if tag == 0xFFFE { std::ptr::read_unaligned((pf as *const u8).add(24) as *const u32) } else { tag as u32 };
        let kind = match (sub, bits) {
            (3, 32) => Sample::F32,
            (1, 16) => Sample::I16,
            (1, 32) => Sample::I32,
            _ => {
                CoTaskMemFree(Some(pf as *const _));
                bail!("unsupported mix format tag {tag:#x}/{sub} {bits} bit");
            }
        };
        let (channels, rate) = (f.nChannels as usize, f.nSamplesPerSec);
        let r = client.Initialize(AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK, 200_000, 0, pf, None);
        CoTaskMemFree(Some(pf as *const _));
        r.context("loopback Initialize")?;
        let cap: IAudioCaptureClient = client.GetService()?;
        client.Start()?;
        super::log(format!("audio: loopback {rate} Hz, {channels} ch"));
        let step = rate as f64 / RATE as f64;
        let mut pos = 0f64; // resampler position within `hist`
        let mut hist: Vec<[f32; 2]> = Vec::new();
        let mut out: Vec<i16> = Vec::with_capacity(PACKET * 4);
        let result = (|| -> Result<()> {
            while !stop.load(Relaxed) {
                std::thread::sleep(Duration::from_millis(3));
                loop {
                    if cap.GetNextPacketSize()? == 0 {
                        break;
                    }
                    let mut data = std::ptr::null_mut();
                    let (mut frames, mut flags) = (0u32, 0u32);
                    cap.GetBuffer(&mut data, &mut frames, &mut flags, None, None)?;
                    let silent = flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0;
                    for i in 0..frames as usize {
                        let s = |c: usize| -> f32 {
                            if silent {
                                return 0.0;
                            }
                            let c = c.min(channels - 1);
                            let idx = i * channels + c;
                            match kind {
                                Sample::F32 => *(data as *const f32).add(idx),
                                Sample::I16 => *(data as *const i16).add(idx) as f32 / 32768.0,
                                Sample::I32 => *(data as *const i32).add(idx) as f32 / 2_147_483_648.0,
                            }
                        };
                        hist.push([s(0), s(1)]);
                    }
                    cap.ReleaseBuffer(frames)?;
                }
                // Linear resampling to 48 kHz (a no-op copy when the device runs at 48 kHz).
                while pos + 1.0 < hist.len() as f64 || (step == 1.0 && (pos as usize) < hist.len()) {
                    let i = pos as usize;
                    let t = (pos - i as f64) as f32;
                    let a = hist[i];
                    let b = if i + 1 < hist.len() { hist[i + 1] } else { a };
                    for c in 0..2 {
                        let v = a[c] + (b[c] - a[c]) * t;
                        out.push((v.clamp(-1.0, 1.0) * 32767.0) as i16);
                    }
                    pos += step;
                }
                let used = (pos as usize).min(hist.len());
                hist.drain(..used);
                pos -= used as f64;
                while out.len() >= PACKET * 2 {
                    let queued_us = (out.len() / 2) as u64 * 1_000_000 / RATE as u64;
                    sink(&out[..PACKET * 2], now_us().saturating_sub(queued_us));
                    out.drain(..PACKET * 2);
                }
            }
            Ok(())
        })();
        let _ = client.Stop();
        result
    }
}
