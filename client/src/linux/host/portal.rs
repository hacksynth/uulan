//! Wayland host integration via XDG Desktop Portal (`org.freedesktop.portal.RemoteDesktop`
//! + `org.freedesktop.portal.ScreenCast`) over D-Bus (`zbus::blocking`).
//!
//! Opens a single portal session that provides:
//! - A PipeWire FD + stream node_id for GStreamer `pipewiresrc` screen capture.
//! - RemoteDesktop input injection (keyboard evdev keycodes, absolute/relative pointer,
//!   buttons, and discrete scroll) without requiring root or `/dev/uinput`.

use anyhow::{anyhow, bail, Context, Result};
use std::collections::HashMap;
use std::os::fd::{IntoRawFd, RawFd};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::Mutex;
use zbus::blocking::{Connection, Proxy};
use zbus::zvariant::{ObjectPath, OwnedFd, OwnedObjectPath, OwnedValue, Value};

const PORTAL_DEST: &str = "org.freedesktop.portal.Desktop";
const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
const IFACE_REMOTE: &str = "org.freedesktop.portal.RemoteDesktop";
const IFACE_SCREENCAST: &str = "org.freedesktop.portal.ScreenCast";
const IFACE_REQUEST: &str = "org.freedesktop.portal.Request";
const IFACE_SESSION: &str = "org.freedesktop.portal.Session";

static TOKEN_SEQ: AtomicU64 = AtomicU64::new(1);

fn next_token(prefix: &str) -> String {
    let n = TOKEN_SEQ.fetch_add(1, Relaxed);
    format!("uulan_{prefix}_{}_{n}", std::process::id())
}

fn sender_segment(conn: &Connection) -> Result<String> {
    let name = conn.unique_name().ok_or_else(|| anyhow!("D-Bus connection has no unique name"))?;
    Ok(name.as_str().trim_start_matches(':').replace('.', "_"))
}

fn request_path(conn: &Connection, token: &str) -> Result<String> {
    Ok(format!("/org/freedesktop/portal/desktop/request/{}/{token}", sender_segment(conn)?))
}

/// Calls a portal method that returns an `ObjectPath` request handle, waits for its `Response`
/// signal, and returns the `results` map when `response == 0`.
fn portal_call<F>(conn: &Connection, token: &str, invoke: F) -> Result<HashMap<String, OwnedValue>>
where
    F: FnOnce() -> Result<OwnedObjectPath>,
{
    let expected = request_path(conn, token)?;
    let req_proxy = Proxy::new(conn, PORTAL_DEST, expected.as_str(), IFACE_REQUEST)
        .context("create portal Request proxy")?;
    let mut signals = req_proxy.receive_signal("Response").context("subscribe to portal Response")?;
    let _actual = invoke()?;
    let msg = signals
        .next()
        .ok_or_else(|| anyhow!("portal Response signal stream ended before reply"))?;
    let (code, results): (u32, HashMap<String, OwnedValue>) = msg.body().deserialize().context("decode portal Response")?;
    if code != 0 {
        bail!("Wayland 共享请求被取消或拒绝 (code={code})");
    }
    Ok(results)
}

pub struct PortalSession {
    conn: Mutex<Connection>,
    session_path: OwnedObjectPath,
    pub node_id: u32,
    pub pipewire_fd: RawFd,
    pub width: u32,
    pub height: u32,
    pub has_input: bool,
}

impl PortalSession {
    /// Opens a Wayland portal session (tries combined RemoteDesktop + ScreenCast first so
    /// input works natively, and falls back to ScreenCast-only on wlroots compositors).
    pub fn open() -> Result<Self> {
        match Self::open_inner(true) {
            Ok(s) => Ok(s),
            Err(e) => {
                crate::host_net::log(format!("portal: RemoteDesktop unavailable ({e:#}); falling back to ScreenCast-only"));
                Self::open_inner(false)
            }
        }
    }

    fn open_inner(with_remote_desktop: bool) -> Result<Self> {
        let conn = Connection::session().context("connect to session D-Bus")?;
        let remote = Proxy::new(&conn, PORTAL_DEST, PORTAL_PATH, IFACE_REMOTE)?;
        let screencast = Proxy::new(&conn, PORTAL_DEST, PORTAL_PATH, IFACE_SCREENCAST)?;
        let main_proxy = if with_remote_desktop { &remote } else { &screencast };

        // 1. CreateSession
        let tok = next_token("create");
        let sess_tok = next_token("sess");
        let res = portal_call(&conn, &tok, || {
            let mut opts: HashMap<&str, Value<'_>> = HashMap::new();
            opts.insert("handle_token", Value::from(tok.as_str()));
            opts.insert("session_handle_token", Value::from(sess_tok.as_str()));
            let p: OwnedObjectPath = main_proxy.call("CreateSession", &(opts,))?;
            Ok(p)
        })?;
        let session_str: String = res
            .get("session_handle")
            .and_then(|v| String::try_from(v.try_clone().ok()?).ok())
            .ok_or_else(|| anyhow!("portal CreateSession did not return session_handle"))?;
        let session_path = OwnedObjectPath::try_from(session_str).context("invalid session_handle ObjectPath")?;

        // 2. SelectDevices (keyboard + pointer) when using RemoteDesktop
        if with_remote_desktop {
            let tok = next_token("dev");
            portal_call(&conn, &tok, || {
                let mut opts: HashMap<&str, Value<'_>> = HashMap::new();
                opts.insert("handle_token", Value::from(tok.as_str()));
                opts.insert("types", Value::from(3u32)); // KEYBOARD (1) | POINTER (2)
                opts.insert("persist_mode", Value::from(2u32));
                let p: OwnedObjectPath = remote.call("SelectDevices", &(session_path.as_ref(), opts))?;
                Ok(p)
            })?;
        }

        // 3. ScreenCast.SelectSources (MONITOR = 1, EMBEDDED cursor = 2)
        let tok = next_token("src");
        portal_call(&conn, &tok, || {
            let mut opts: HashMap<&str, Value<'_>> = HashMap::new();
            opts.insert("handle_token", Value::from(tok.as_str()));
            opts.insert("types", Value::from(1u32)); // MONITOR
            opts.insert("multiple", Value::from(false));
            opts.insert("cursor_mode", Value::from(2u32)); // embedded cursor
            opts.insert("persist_mode", Value::from(2u32));
            let p: OwnedObjectPath = screencast.call("SelectSources", &(session_path.as_ref(), opts))?;
            Ok(p)
        })?;

        // 4. Start
        let tok = next_token("start");
        let start_res = portal_call(&conn, &tok, || {
            let mut opts: HashMap<&str, Value<'_>> = HashMap::new();
            opts.insert("handle_token", Value::from(tok.as_str()));
            let p: OwnedObjectPath = main_proxy.call("Start", &(session_path.as_ref(), "", opts))?;
            Ok(p)
        })?;

        let streams_val = start_res
            .get("streams")
            .ok_or_else(|| anyhow!("portal Start response missing streams"))?;
        let streams: Vec<(u32, HashMap<String, OwnedValue>)> =
            streams_val.try_clone()?.try_into().context("decode portal streams list")?;
        let (node_id, props) = streams.into_iter().next().ok_or_else(|| anyhow!("portal returned 0 streams"))?;
        let (width, height) = props
            .get("size")
            .and_then(|v| <(i32, i32)>::try_from(v.try_clone().ok()?).ok())
            .filter(|(w, h)| *w > 0 && *h > 0)
            .map(|(w, h)| (w as u32, h as u32))
            .unwrap_or((1920, 1080));

        // 5. OpenPipeWireRemote
        let empty: HashMap<&str, Value<'_>> = HashMap::new();
        let fd: OwnedFd = screencast
            .call("OpenPipeWireRemote", &(session_path.as_ref(), empty))
            .context("OpenPipeWireRemote")?;
        let pipewire_fd = fd.into_raw_fd();

        Ok(PortalSession {
            conn: Mutex::new(conn),
            session_path,
            node_id,
            pipewire_fd,
            width,
            height,
            has_input: with_remote_desktop,
        })
    }

    pub fn notify_key(&self, evdev_keycode: u16, down: bool) {
        if !self.has_input {
            return;
        }
        let Ok(conn) = self.conn.lock() else { return };
        let Ok(proxy) = Proxy::new(&conn, PORTAL_DEST, PORTAL_PATH, IFACE_REMOTE) else { return };
        let empty: HashMap<&str, Value<'_>> = HashMap::new();
        let _: std::result::Result<(), _> = proxy.call(
            "NotifyKeyboardKeycode",
            &(self.session_path.as_ref(), empty, evdev_keycode as i32, if down { 1u32 } else { 0u32 }),
        );
    }

    pub fn notify_pointer_abs(&self, x: f64, y: f64) {
        if !self.has_input {
            return;
        }
        let Ok(conn) = self.conn.lock() else { return };
        let Ok(proxy) = Proxy::new(&conn, PORTAL_DEST, PORTAL_PATH, IFACE_REMOTE) else { return };
        let empty: HashMap<&str, Value<'_>> = HashMap::new();
        let _: std::result::Result<(), _> =
            proxy.call("NotifyPointerMotionAbsolute", &(self.session_path.as_ref(), empty, self.node_id, x, y));
    }

    pub fn notify_pointer_rel(&self, dx: f64, dy: f64) {
        if !self.has_input {
            return;
        }
        let Ok(conn) = self.conn.lock() else { return };
        let Ok(proxy) = Proxy::new(&conn, PORTAL_DEST, PORTAL_PATH, IFACE_REMOTE) else { return };
        let empty: HashMap<&str, Value<'_>> = HashMap::new();
        let _: std::result::Result<(), _> =
            proxy.call("NotifyPointerMotion", &(self.session_path.as_ref(), empty, dx, dy));
    }

    pub fn notify_pointer_button(&self, linux_btn: i32, down: bool) {
        if !self.has_input {
            return;
        }
        let Ok(conn) = self.conn.lock() else { return };
        let Ok(proxy) = Proxy::new(&conn, PORTAL_DEST, PORTAL_PATH, IFACE_REMOTE) else { return };
        let empty: HashMap<&str, Value<'_>> = HashMap::new();
        let _: std::result::Result<(), _> = proxy.call(
            "NotifyPointerButton",
            &(self.session_path.as_ref(), empty, linux_btn, if down { 1u32 } else { 0u32 }),
        );
    }

    pub fn notify_pointer_scroll(&self, axis: u32, steps: i32) {
        if !self.has_input || steps == 0 {
            return;
        }
        let Ok(conn) = self.conn.lock() else { return };
        let Ok(proxy) = Proxy::new(&conn, PORTAL_DEST, PORTAL_PATH, IFACE_REMOTE) else { return };
        let empty: HashMap<&str, Value<'_>> = HashMap::new();
        let _: std::result::Result<(), _> =
            proxy.call("NotifyPointerAxisDiscrete", &(self.session_path.as_ref(), empty, axis, steps));
    }
}

impl Drop for PortalSession {
    fn drop(&mut self) {
        if let Ok(conn) = self.conn.lock() {
            let path: ObjectPath<'_> = self.session_path.as_ref();
            if let Ok(proxy) = Proxy::new(&conn, PORTAL_DEST, path, IFACE_SESSION) {
                let _: std::result::Result<(), _> = proxy.call("Close", &());
            }
        }
        if self.pipewire_fd >= 0 {
            unsafe {
                libc::close(self.pipewire_fd);
            }
            self.pipewire_fd = -1;
        }
    }
}
