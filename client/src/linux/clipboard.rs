//! Bidirectional UTF-8 text clipboard sync for Linux (X11 native via `x11rb` + Wayland via `wl-paste`/`wl-copy`).
//! Normalizes line endings to `\n` on the wire per PROTOCOL.md.

use std::io::Write;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const MAX_CLIPBOARD_BYTES: usize = 512 * 1024;

pub struct Clipboard {
    stop: Arc<AtomicBool>,
    last: Arc<Mutex<String>>,
    /// Text we currently own on the X11 CLIPBOARD selection (when using native X11 backend).
    owned: Arc<Mutex<Option<String>>>,
    want_claim: Arc<AtomicBool>,
    use_wayland: bool,
}

impl Clipboard {
    pub fn start(on_local: impl Fn(String) + Send + Sync + 'static) -> Arc<Self> {
        let use_wayland = std::env::var_os("WAYLAND_DISPLAY").is_some()
            && Command::new("wl-paste").arg("--version").stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok()
            && Command::new("wl-copy").arg("--version").stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok();

        let cb = Arc::new(Clipboard {
            stop: Arc::new(AtomicBool::new(false)),
            last: Arc::new(Mutex::new(String::new())),
            owned: Arc::new(Mutex::new(None)),
            want_claim: Arc::new(AtomicBool::new(false)),
            use_wayland,
        });
        let cb2 = cb.clone();
        let on_local = Arc::new(on_local);
        let _ = std::thread::Builder::new().name("linux-clipboard".into()).spawn(move || {
            if cb2.use_wayland {
                wayland_loop(cb2, on_local);
            } else {
                x11_loop(cb2, on_local);
            }
        });
        cb
    }

    pub fn apply(&self, text: String) {
        let normalized = text.replace("\r\n", "\n");
        if normalized.len() > MAX_CLIPBOARD_BYTES {
            return;
        }
        *self.last.lock().unwrap() = normalized.clone();
        if self.use_wayland {
            if let Ok(mut child) = Command::new("wl-copy").stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null()).spawn() {
                if let Some(mut stdin) = child.stdin.take() {
                    let _ = stdin.write_all(normalized.as_bytes());
                }
                let _ = child.wait();
            }
        } else {
            *self.owned.lock().unwrap() = Some(normalized);
            self.want_claim.store(true, Relaxed);
        }
    }

    pub fn stop(&self) {
        self.stop.store(true, Relaxed);
    }
}

impl Drop for Clipboard {
    fn drop(&mut self) {
        self.stop();
    }
}

fn wayland_loop(cb: Arc<Clipboard>, on_local: Arc<dyn Fn(String) + Send + Sync>) {
    // Seed initial clipboard so we don't blast pre-existing clipboard on connect.
    if let Some(t) = read_wayland() {
        *cb.last.lock().unwrap() = t;
    }
    while !cb.stop.load(Relaxed) {
        std::thread::sleep(Duration::from_millis(300));
        if cb.stop.load(Relaxed) {
            break;
        }
        if let Some(text) = read_wayland() {
            if text.len() <= MAX_CLIPBOARD_BYTES {
                let mut last = cb.last.lock().unwrap();
                if *last != text {
                    *last = text.clone();
                    drop(last);
                    on_local(text);
                }
            }
        }
    }
}

fn read_wayland() -> Option<String> {
    let out = Command::new("wl-paste")
        .args(["--no-newline", "--type", "text/plain;charset=utf-8"])
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8(out.stdout).ok()?;
    Some(s.replace("\r\n", "\n"))
}

fn x11_loop(cb: Arc<Clipboard>, on_local: Arc<dyn Fn(String) + Send + Sync>) {
    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::*;
    use x11rb::protocol::Event;
    use x11rb::wrapper::ConnectionExt as _;

    let Ok((conn, screen_num)) = x11rb::connect(None) else {
        return;
    };
    let screen = &conn.setup().roots[screen_num];
    let Ok(win) = conn.generate_id() else { return };
    if conn
        .create_window(
            screen.root_depth,
            win,
            screen.root,
            0,
            0,
            1,
            1,
            0,
            WindowClass::INPUT_OUTPUT,
            0,
            &CreateWindowAux::new(),
        )
        .is_err()
    {
        return;
    }

    let intern = |name: &[u8]| -> Option<Atom> {
        conn.intern_atom(false, name).ok()?.reply().ok().map(|r| r.atom)
    };
    let (Some(a_clipboard), Some(a_utf8), Some(a_targets), Some(a_prop), Some(a_text_plain)) = (
        intern(b"CLIPBOARD"),
        intern(b"UTF8_STRING"),
        intern(b"TARGETS"),
        intern(b"UULAN_CLIP"),
        intern(b"text/plain;charset=utf-8"),
    ) else {
        return;
    };
    let _ = conn.flush();

    // Seed current clipboard owner so we only react to subsequent changes.
    let mut last_owner = conn.get_selection_owner(a_clipboard).ok().and_then(|c| c.reply().ok()).map(|r| r.owner).unwrap_or(0);
    let mut last_poll = Instant::now();
    let mut pending_read = false;

    while !cb.stop.load(Relaxed) {
        if cb.want_claim.swap(false, Relaxed) {
            let _ = conn.set_selection_owner(win, a_clipboard, x11rb::CURRENT_TIME);
            let _ = conn.flush();
            last_owner = win;
        }

        // Drain pending X11 events (SelectionRequest for our owned text, SelectionNotify for reads).
        while let Ok(Some(ev)) = conn.poll_for_event() {
            match ev {
                Event::SelectionRequest(req) => {
                    let mut prop = req.property;
                    if prop == x11rb::NONE {
                        prop = req.target;
                    }
                    let handled = if req.target == a_targets {
                        let targets = [a_targets, a_utf8, a_text_plain, AtomEnum::STRING.into()];
                        conn.change_property32(PropMode::REPLACE, req.requestor, prop, AtomEnum::ATOM, &targets).is_ok()
                    } else if req.target == a_utf8 || req.target == a_text_plain || req.target == Atom::from(AtomEnum::STRING) {
                        if let Some(text) = cb.owned.lock().unwrap().as_ref() {
                            conn.change_property8(PropMode::REPLACE, req.requestor, prop, req.target, text.as_bytes()).is_ok()
                        } else {
                            false
                        }
                    } else {
                        false
                    };
                    let notify = SelectionNotifyEvent {
                        response_type: SELECTION_NOTIFY_EVENT,
                        sequence: 0,
                        time: req.time,
                        requestor: req.requestor,
                        selection: req.selection,
                        target: req.target,
                        property: if handled { prop } else { x11rb::NONE },
                    };
                    let _ = conn.send_event(false, req.requestor, EventMask::NO_EVENT, notify);
                    let _ = conn.flush();
                }
                Event::SelectionNotify(ev) => {
                    pending_read = false;
                    if ev.property != x11rb::NONE {
                        if let Ok(cookie) = conn.get_property(true, win, ev.property, AtomEnum::ANY, 0, (MAX_CLIPBOARD_BYTES / 4) as u32) {
                            if let Ok(reply) = cookie.reply() {
                                if let Ok(text) = String::from_utf8(reply.value) {
                                    let text = text.replace("\r\n", "\n");
                                    let mut last = cb.last.lock().unwrap();
                                    if *last != text {
                                        *last = text.clone();
                                        drop(last);
                                        on_local(text);
                                    }
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
        }

        if last_poll.elapsed() >= Duration::from_millis(300) {
            last_poll = Instant::now();
            if let Ok(cookie) = conn.get_selection_owner(a_clipboard) {
                if let Ok(reply) = cookie.reply() {
                    if reply.owner != win && reply.owner != 0 {
                        if reply.owner != last_owner || !pending_read {
                            last_owner = reply.owner;
                            pending_read = true;
                            let _ = conn.convert_selection(win, a_clipboard, a_utf8, a_prop, x11rb::CURRENT_TIME);
                            let _ = conn.flush();
                        }
                    }
                }
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let _ = conn.destroy_window(win);
}
