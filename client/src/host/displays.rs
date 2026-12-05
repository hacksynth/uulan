//! This PC's monitors, as the DXGI outputs Desktop Duplication captures.

use crate::proto::DisplayInfo;
use std::collections::HashMap;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Dxgi::*;

#[derive(Clone, Debug)]
pub struct Display {
    /// N of `\\.\DISPLAYN`: stable while the monitor stays plugged in.
    pub id: u32,
    pub name: String,
    /// GDI device name, `\\.\DISPLAYN`.
    pub device: String,
    /// Desktop coordinates in physical pixels.
    pub rect: RECT,
    pub main: bool,
    pub vendor: u32,
    pub adapter: String,
}

impl Display {
    pub fn width(&self) -> u32 {
        (self.rect.right - self.rect.left).max(0) as u32
    }
    pub fn height(&self) -> u32 {
        (self.rect.bottom - self.rect.top).max(0) as u32
    }
}

fn wide(s: &[u16]) -> String {
    let n = s.iter().position(|&c| c == 0).unwrap_or(s.len());
    String::from_utf16_lossy(&s[..n])
}

/// Every attached output of every hardware adapter, sorted by id.
pub fn all() -> Vec<Display> {
    let names = unsafe { friendly_names() };
    let mut out = Vec::new();
    unsafe {
        let Ok(f) = CreateDXGIFactory1::<IDXGIFactory1>() else { return out };
        for a in 0.. {
            let Ok(ad) = f.EnumAdapters1(a) else { break };
            let Ok(desc) = ad.GetDesc1() else { continue };
            if desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 {
                continue;
            }
            for o in 0.. {
                let Ok(output) = ad.EnumOutputs(o) else { break };
                let Ok(d) = output.GetDesc() else { continue };
                if !d.AttachedToDesktop.as_bool() {
                    continue;
                }
                let device = wide(&d.DeviceName);
                let digits: String = device.chars().rev().take_while(|c| c.is_ascii_digit()).collect();
                let id = digits.chars().rev().collect::<String>().parse().unwrap_or(out.len() as u32 + 1);
                let rect = d.DesktopCoordinates;
                out.push(Display {
                    id,
                    name: names.get(&device).cloned().filter(|n| !n.is_empty()).unwrap_or_else(|| format!("显示器 {id}")),
                    device,
                    rect,
                    main: rect.left == 0 && rect.top == 0,
                    vendor: desc.VendorId,
                    adapter: wide(&desc.Description),
                });
            }
        }
    }
    out.sort_by_key(|d| d.id);
    out
}

pub fn infos(v: &[Display]) -> Vec<DisplayInfo> {
    v.iter()
        .map(|d| DisplayInfo {
            id: d.id,
            width: d.width().min(65535) as u16,
            height: d.height().min(65535) as u16,
            main: d.main,
            name: d.name.clone(),
        })
        .collect()
}

/// The display a viewer asked for, else the main one, else the first.
pub fn choose(v: &[Display], id: u32) -> Option<Display> {
    v.iter().find(|d| d.id == id).or_else(|| v.iter().find(|d| d.main)).or(v.first()).cloned()
}

/// Finds the adapter and output of `d` again (COM objects stay on the thread that uses them).
pub fn open(d: &Display) -> Option<(IDXGIAdapter1, IDXGIOutput1)> {
    unsafe {
        let f = CreateDXGIFactory1::<IDXGIFactory1>().ok()?;
        for a in 0.. {
            let ad = f.EnumAdapters1(a).ok()?;
            for o in 0.. {
                let Ok(output) = ad.EnumOutputs(o) else { break };
                let Ok(desc) = output.GetDesc() else { continue };
                if wide(&desc.DeviceName) == d.device {
                    return Some((ad, windows::core::Interface::cast(&output).ok()?));
                }
            }
        }
        None
    }
}

/// `\\.\DISPLAYN` -> monitor model name (e.g. "DELL U2723QE").
unsafe fn friendly_names() -> HashMap<String, String> {
    use windows::Win32::Devices::Display::*;
    let mut map = HashMap::new();
    let (mut np, mut nm) = (0u32, 0u32);
    if GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut np, &mut nm).is_err() {
        return map;
    }
    let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); np as usize];
    let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); nm as usize];
    if QueryDisplayConfig(QDC_ONLY_ACTIVE_PATHS, &mut np, paths.as_mut_ptr(), &mut nm, modes.as_mut_ptr(), None).is_err() {
        return map;
    }
    for p in &paths[..np as usize] {
        let mut src = DISPLAYCONFIG_SOURCE_DEVICE_NAME::default();
        src.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME;
        src.header.size = std::mem::size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32;
        src.header.adapterId = p.sourceInfo.adapterId;
        src.header.id = p.sourceInfo.id;
        if DisplayConfigGetDeviceInfo(&mut src.header) != 0 {
            continue;
        }
        let mut tgt = DISPLAYCONFIG_TARGET_DEVICE_NAME::default();
        tgt.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME;
        tgt.header.size = std::mem::size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>() as u32;
        tgt.header.adapterId = p.targetInfo.adapterId;
        tgt.header.id = p.targetInfo.id;
        if DisplayConfigGetDeviceInfo(&mut tgt.header) != 0 {
            continue;
        }
        map.insert(wide(&src.viewGdiDeviceName), wide(&tgt.monitorFriendlyDeviceName));
    }
    map
}
