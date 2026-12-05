//! Plays the Mac's sound: WASAPI shared mode, event driven, small buffer.
//! Pulls from whichever connection's AudioQueue is current (none = silence).

use super::Shared;
use anyhow::{Context, Result};
use std::sync::atomic::Ordering::Relaxed;
use std::time::Duration;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_ALL};
use windows::Win32::System::Threading::{
    CreateEventW, GetCurrentThread, SetThreadPriority, WaitForSingleObject, THREAD_PRIORITY_TIME_CRITICAL,
};

const RATE: u32 = 48_000;
const CHANNELS: u16 = 2;
/// Requested WASAPI buffer (100 ns units): 20 ms.
const BUFFER_HNS: i64 = 200_000;
/// Queued audio we wait for before (re)starting playback, against network jitter.
const PREBUFFER_MS: u32 = 20;

pub fn run(shared: &Shared) {
    let _com = super::ComGuard::init();
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL);
    }
    while !shared.quit.load(Relaxed) {
        // Returns on errors such as the default device changing or being unplugged.
        if let Err(e) = play(shared) {
            eprintln!("audio: {e:#}");
            for _ in 0..10 {
                if shared.quit.load(Relaxed) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }
}

struct Event(HANDLE);
impl Drop for Event {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

fn play(shared: &Shared) -> Result<()> {
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).context("MMDeviceEnumerator")?;
        let device = enumerator.GetDefaultAudioEndpoint(eRender, eConsole).context("no audio output device")?;
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None).context("IAudioClient")?;
        let block = CHANNELS * 2;
        let fmt = WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_PCM as u16,
            nChannels: CHANNELS,
            nSamplesPerSec: RATE,
            nAvgBytesPerSec: RATE * block as u32,
            nBlockAlign: block,
            wBitsPerSample: 16,
            cbSize: 0,
        };
        // AUTOCONVERTPCM lets Windows resample our 48 kHz s16 to the device mix format.
        let flags = AUDCLNT_STREAMFLAGS_EVENTCALLBACK
            | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
            | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
        client
            .Initialize(AUDCLNT_SHAREMODE_SHARED, flags, BUFFER_HNS, 0, &fmt, None)
            .context("IAudioClient::Initialize")?;
        let event = Event(CreateEventW(None, false, false, None)?);
        client.SetEventHandle(event.0)?;
        let frames = client.GetBufferSize()?;
        let render: IAudioRenderClient = client.GetService()?;
        client.Start()?;
        let result = (|| -> Result<()> {
            while !shared.quit.load(Relaxed) {
                WaitForSingleObject(event.0, 100);
                let padding = client.GetCurrentPadding()?;
                let avail = frames.saturating_sub(padding);
                if avail == 0 {
                    continue;
                }
                let data = render.GetBuffer(avail)?;
                let out = std::slice::from_raw_parts_mut(data as *mut i16, avail as usize * CHANNELS as usize);
                let queue = shared.audio.lock().unwrap().clone();
                match queue {
                    Some(q) if q.format() == Some((RATE, CHANNELS)) => {
                        q.pop(out, PREBUFFER_MS);
                    }
                    _ => out.fill(0),
                }
                render.ReleaseBuffer(avail, 0)?;
            }
            Ok(())
        })();
        let _ = client.Stop();
        result
    }
}
