//! Linux display enumeration: X11 RandR monitors, with a Wayland fallback when RandR is absent.

use crate::proto::DisplayInfo;

#[derive(Clone, Debug)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Debug)]
pub struct Display {
    pub id: u32,
    pub name: String,
    pub rect: Rect,
    pub main: bool,
    pub backend: &'static str,
}

impl Display {
    pub fn width(&self) -> u32 {
        self.rect.width
    }

    pub fn height(&self) -> u32 {
        self.rect.height
    }
}

pub fn is_wayland_session() -> bool {
    match std::env::var("UULAN_HOST_BACKEND").as_deref() {
        Ok("x11") => return false,
        Ok("wayland") => return true,
        _ => {}
    }
    std::env::var_os("WAYLAND_DISPLAY").is_some()
        || std::env::var("XDG_SESSION_TYPE").is_ok_and(|s| s.eq_ignore_ascii_case("wayland"))
}

pub fn all() -> Vec<Display> {
    if !is_wayland_session() {
        if let Some(ds) = x11_displays() {
            if !ds.is_empty() {
                return ds;
            }
        }
    }
    // On Wayland, XWayland RandR often reflects the current monitor sizes for discovery preview,
    // while actual capture goes through xdg-desktop-portal + PipeWire.
    if let Some(mut ds) = x11_displays() {
        if !ds.is_empty() {
            for d in &mut ds {
                d.backend = "Wayland/Portal";
            }
            return ds;
        }
    }
    vec![Display {
        id: 1,
        name: "Wayland Display".into(),
        rect: Rect { left: 0, top: 0, width: 1920, height: 1080 },
        main: true,
        backend: "Wayland/Portal",
    }]
}

fn x11_displays() -> Option<Vec<Display>> {
    use x11rb::connection::Connection;
    use x11rb::protocol::randr::ConnectionExt as _;
    use x11rb::protocol::xproto::ConnectionExt as _;

    let (conn, screen_num) = x11rb::connect(None).ok()?;
    let screen = &conn.setup().roots[screen_num];
    let root = screen.root;

    let mut out = Vec::new();
    if let Ok(cookie) = conn.randr_get_monitors(root, true) {
        if let Ok(reply) = cookie.reply() {
            for (idx, m) in reply.monitors.iter().enumerate() {
                if m.width == 0 || m.height == 0 {
                    continue;
                }
                let name = conn
                    .get_atom_name(m.name)
                    .ok()
                    .and_then(|c| c.reply().ok())
                    .map(|r| String::from_utf8_lossy(&r.name).into_owned())
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| format!("Display {}", idx + 1));
                out.push(Display {
                    id: (idx as u32) + 1,
                    name,
                    rect: Rect { left: m.x as i32, top: m.y as i32, width: m.width as u32, height: m.height as u32 },
                    main: m.primary,
                    backend: "X11/SHM",
                });
            }
        }
    }

    if out.is_empty() {
        out.push(Display {
            id: 1,
            name: "X11 Screen".into(),
            rect: Rect {
                left: 0,
                top: 0,
                width: screen.width_in_pixels as u32,
                height: screen.height_in_pixels as u32,
            },
            main: true,
            backend: "X11/SHM",
        });
    } else if !out.iter().any(|d| d.main) {
        out[0].main = true;
    }
    Some(out)
}

pub fn choose(all: &[Display], id: u32) -> Option<Display> {
    if id != 0 {
        if let Some(d) = all.iter().find(|d| d.id == id) {
            return Some(d.clone());
        }
    }
    all.iter().find(|d| d.main).or_else(|| all.first()).cloned()
}

pub fn infos(all: &[Display]) -> Vec<DisplayInfo> {
    all.iter()
        .map(|d| DisplayInfo {
            id: d.id,
            width: d.width().min(u16::MAX as u32) as u16,
            height: d.height().min(u16::MAX as u32) as u16,
            main: d.main,
            name: d.name.clone(),
        })
        .collect()
}
