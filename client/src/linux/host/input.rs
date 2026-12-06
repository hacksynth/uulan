//! Linux host input injection:
//! - X11: XTest extension (`x11rb::protocol::xtest::fake_input`)
//! - Wayland: XDG Desktop Portal `org.freedesktop.portal.RemoteDesktop`

use super::displays::Rect;
use super::portal::PortalSession;
use crate::linux::keymap;
use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use x11rb::connection::Connection;
use x11rb::protocol::xproto::{
    BUTTON_PRESS_EVENT, BUTTON_RELEASE_EVENT, KEY_PRESS_EVENT, KEY_RELEASE_EVENT, MOTION_NOTIFY_EVENT,
};
use x11rb::protocol::xtest::ConnectionExt as _;
use x11rb::rust_connection::RustConnection;

enum Backend {
    X11(Mutex<X11Input>),
    Wayland(Arc<PortalSession>),
    None,
}

struct X11Input {
    conn: RustConnection,
    root: u32,
}

#[derive(Default)]
struct State {
    keys: HashSet<u16>,
    buttons: u8,
    scroll_acc_x: i32,
    scroll_acc_y: i32,
}

pub struct Injector {
    rect: Rect,
    backend: Backend,
    state: Mutex<State>,
}

impl Injector {
    pub fn new(rect: Rect, portal: Option<Arc<PortalSession>>) -> Self {
        let backend = if let Some(p) = portal {
            if p.has_input {
                Backend::Wayland(p)
            } else if let Ok((conn, screen)) = x11rb::connect(None) {
                let root = conn.setup().roots[screen].root;
                Backend::X11(Mutex::new(X11Input { conn, root }))
            } else {
                Backend::None
            }
        } else if let Ok((conn, screen)) = x11rb::connect(None) {
            let root = conn.setup().roots[screen].root;
            Backend::X11(Mutex::new(X11Input { conn, root }))
        } else {
            Backend::None
        };
        Injector { rect, backend, state: Mutex::new(State::default()) }
    }

    fn point(&self, x: u16, y: u16) -> (i32, i32) {
        let px = self.rect.left + ((x as i64 * self.rect.width as i64) / 65536) as i32;
        let py = self.rect.top + ((y as i64 * self.rect.height as i64) / 65536) as i32;
        (px, py)
    }

    pub fn mouse_move(&self, x: u16, y: u16) {
        match &self.backend {
            Backend::X11(m) => {
                let (px, py) = self.point(x, y);
                if let Ok(x11) = m.lock() {
                    let _ = x11.conn.xtest_fake_input(
                        MOTION_NOTIFY_EVENT,
                        0, // absolute
                        x11rb::CURRENT_TIME,
                        x11.root,
                        px.clamp(i16::MIN as i32, i16::MAX as i32) as i16,
                        py.clamp(i16::MIN as i32, i16::MAX as i32) as i16,
                        0,
                    );
                    let _ = x11.conn.flush();
                }
            }
            Backend::Wayland(p) => {
                let px = (x as f64 / 65535.0) * (p.width as f64);
                let py = (y as f64 / 65535.0) * (p.height as f64);
                p.notify_pointer_abs(px, py);
            }
            Backend::None => {}
        }
    }

    pub fn mouse_rel(&self, dx: i16, dy: i16) {
        match &self.backend {
            Backend::X11(m) => {
                if let Ok(x11) = m.lock() {
                    let _ = x11.conn.xtest_fake_input(
                        MOTION_NOTIFY_EVENT,
                        1, // relative
                        x11rb::CURRENT_TIME,
                        x11rb::NONE,
                        dx,
                        dy,
                        0,
                    );
                    let _ = x11.conn.flush();
                }
            }
            Backend::Wayland(p) => p.notify_pointer_rel(dx as f64, dy as f64),
            Backend::None => {}
        }
    }

    pub fn button(&self, b: u8, down: bool, x: u16, y: u16, at_current: bool) {
        if b > 4 {
            return;
        }
        if !at_current {
            self.mouse_move(x, y);
        }
        {
            let mut st = self.state.lock().unwrap();
            let bit = 1u8 << b;
            if down {
                st.buttons |= bit;
            } else {
                st.buttons &= !bit;
            }
        }
        self.send_button(b, down);
    }

    fn send_button(&self, b: u8, down: bool) {
        match &self.backend {
            Backend::X11(m) => {
                // X11 button numbers: 1=left, 3=right, 2=middle, 8=back(X1), 9=forward(X2).
                let xbtn = match b {
                    0 => 1,
                    1 => 3,
                    2 => 2,
                    3 => 8,
                    4 => 9,
                    _ => return,
                };
                let ty = if down { BUTTON_PRESS_EVENT } else { BUTTON_RELEASE_EVENT };
                if let Ok(x11) = m.lock() {
                    let _ = x11.conn.xtest_fake_input(ty, xbtn, x11rb::CURRENT_TIME, x11rb::NONE, 0, 0, 0);
                    let _ = x11.conn.flush();
                }
            }
            Backend::Wayland(p) => {
                // Linux input-event-codes.h: BTN_LEFT=0x110..BTN_EXTRA=0x114
                let lbtn = match b {
                    0 => 0x110,
                    1 => 0x111,
                    2 => 0x112,
                    3 => 0x113,
                    4 => 0x114,
                    _ => return,
                };
                p.notify_pointer_button(lbtn, down);
            }
            Backend::None => {}
        }
    }

    /// 1/120 notch units; dy > 0 = up, dx > 0 = right.
    pub fn scroll(&self, dx: i16, dy: i16) {
        let (steps_x, steps_y) = {
            let mut st = self.state.lock().unwrap();
            st.scroll_acc_x += dx as i32;
            st.scroll_acc_y += dy as i32;
            let sx = st.scroll_acc_x / 120;
            let sy = st.scroll_acc_y / 120;
            st.scroll_acc_x -= sx * 120;
            st.scroll_acc_y -= sy * 120;
            (sx, sy)
        };
        match &self.backend {
            Backend::X11(m) => {
                if let Ok(x11) = m.lock() {
                    let mut click = |btn: u8, count: i32| {
                        for _ in 0..count.abs().min(20) {
                            let _ = x11.conn.xtest_fake_input(BUTTON_PRESS_EVENT, btn, x11rb::CURRENT_TIME, x11rb::NONE, 0, 0, 0);
                            let _ = x11.conn.xtest_fake_input(BUTTON_RELEASE_EVENT, btn, x11rb::CURRENT_TIME, x11rb::NONE, 0, 0, 0);
                        }
                    };
                    if steps_y > 0 {
                        click(4, steps_y);
                    } else if steps_y < 0 {
                        click(5, -steps_y);
                    }
                    if steps_x < 0 {
                        click(6, -steps_x);
                    } else if steps_x > 0 {
                        click(7, steps_x);
                    }
                    let _ = x11.conn.flush();
                }
            }
            Backend::Wayland(p) => {
                if steps_y != 0 {
                    // Wayland discrete vertical axis: positive is down, protocol dy > 0 is up.
                    p.notify_pointer_scroll(0, -steps_y);
                }
                if steps_x != 0 {
                    p.notify_pointer_scroll(1, steps_x);
                }
            }
            Backend::None => {}
        }
    }

    pub fn key(&self, sc: u16, down: bool) {
        {
            let mut st = self.state.lock().unwrap();
            if down {
                st.keys.insert(sc);
            } else {
                st.keys.remove(&sc);
            }
        }
        self.send_key(sc, down);
    }

    fn send_key(&self, sc: u16, down: bool) {
        match &self.backend {
            Backend::X11(m) => {
                let Some(xk) = keymap::scancode_to_x11_keycode(sc) else { return };
                let ty = if down { KEY_PRESS_EVENT } else { KEY_RELEASE_EVENT };
                if let Ok(x11) = m.lock() {
                    let _ = x11.conn.xtest_fake_input(ty, xk, x11rb::CURRENT_TIME, x11rb::NONE, 0, 0, 0);
                    let _ = x11.conn.flush();
                }
            }
            Backend::Wayland(p) => {
                let Some(ev) = keymap::scancode_to_evdev(sc) else { return };
                p.notify_key(ev, down);
            }
            Backend::None => {}
        }
    }

    pub fn release_all(&self) {
        let (keys, buttons) = {
            let mut st = self.state.lock().unwrap();
            let keys: Vec<u16> = st.keys.drain().collect();
            let buttons = st.buttons;
            st.buttons = 0;
            (keys, buttons)
        };
        for sc in keys {
            self.send_key(sc, false);
        }
        for b in 0..5u8 {
            if buttons & (1 << b) != 0 {
                self.send_button(b, false);
            }
        }
    }
}
