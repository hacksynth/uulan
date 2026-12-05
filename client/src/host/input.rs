//! Injects the viewer's keyboard and mouse with SendInput.
//! Keys arrive as PC Set-1 scancodes (0xE0xx = extended), which Windows takes as they are.

use std::collections::HashSet;
use std::sync::Mutex;
use windows::Win32::Foundation::RECT;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
};

pub struct Injector {
    /// The captured monitor in desktop coordinates.
    rect: RECT,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    keys: HashSet<u16>,
    buttons: u8,
    pos: (i32, i32),
}

fn send(inputs: &[INPUT]) {
    check_foreground();
    unsafe {
        SendInput(inputs, std::mem::size_of::<INPUT>() as i32);
    }
}

/// Windows drops injected input aimed at a window whose process runs as administrator unless we
/// do too (UIPI), and SendInput doesn't report it: the viewer just can't do anything (not even
/// click elsewhere) while such a window (Task Manager, an admin terminal, an installer) has the
/// focus. Checked at most once a second while input arrives; logged once per such window.
fn check_foreground() {
    use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
    static LAST_US: AtomicU64 = AtomicU64::new(0);
    static WARNED_PID: AtomicU32 = AtomicU32::new(0);
    let now = crate::net::now_us();
    let last = LAST_US.load(Relaxed);
    if last != 0 && now.saturating_sub(last) < 1_000_000 {
        return;
    }
    LAST_US.store(now, Relaxed);
    if self_elevated() {
        return;
    }
    let mut pid = 0u32;
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.0.is_null() {
            return;
        }
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
    }
    if pid == 0 {
        return;
    }
    // None: its token is off limits to us, which also means higher rights.
    if process_elevated(pid) == Some(false) {
        WARNED_PID.store(0, Relaxed);
    } else if WARNED_PID.swap(pid, Relaxed) != pid {
        super::log(format!(
            "input: the foreground window ({}) runs as administrator; Windows drops the viewer's input \
             to it unless uulan runs as administrator too",
            process_name(pid)
        ));
    }
}

fn self_elevated() -> bool {
    static ELEVATED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ELEVATED.get_or_init(|| token_elevated(unsafe { windows::Win32::System::Threading::GetCurrentProcess() }) == Some(true))
}

fn process_elevated(pid: u32) -> Option<bool> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let r = token_elevated(h);
        let _ = CloseHandle(h);
        r
    }
}

fn token_elevated(process: windows::Win32::Foundation::HANDLE) -> Option<bool> {
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY};
    use windows::Win32::System::Threading::OpenProcessToken;
    unsafe {
        let mut tok = HANDLE::default();
        OpenProcessToken(process, TOKEN_QUERY, &mut tok).ok()?;
        let mut e = TOKEN_ELEVATION::default();
        let mut len = 0u32;
        let r = GetTokenInformation(
            tok,
            TokenElevation,
            Some(&mut e as *mut _ as *mut std::ffi::c_void),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut len,
        );
        let _ = CloseHandle(tok);
        r.ok().map(|_| e.TokenIsElevated != 0)
    }
}

fn process_name(pid: u32) -> String {
    use windows::core::PWSTR;
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return format!("pid {pid}");
        };
        let mut buf = [0u16; 520];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).is_ok();
        let _ = CloseHandle(h);
        if !ok {
            return format!("pid {pid}");
        }
        let path = String::from_utf16_lossy(&buf[..len as usize]);
        path.rsplit('\\').next().unwrap_or(&path).to_string()
    }
}

fn mouse(dx: i32, dy: i32, data: i32, flags: MOUSE_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT { dx, dy, mouseData: data as u32, dwFlags: flags, time: 0, dwExtraInfo: 0 },
        },
    }
}

impl Injector {
    pub fn new(rect: RECT) -> Self {
        let pos = ((rect.left + rect.right) / 2, (rect.top + rect.bottom) / 2);
        Injector { rect, state: Mutex::new(State { pos, ..Default::default() }) }
    }

    /// 0..65535 over the stream -> desktop pixel.
    fn point(&self, x: u16, y: u16) -> (i32, i32) {
        let w = (self.rect.right - self.rect.left) as i64;
        let h = (self.rect.bottom - self.rect.top) as i64;
        (self.rect.left + (x as i64 * w / 65536) as i32, self.rect.top + (y as i64 * h / 65536) as i32)
    }

    /// Absolute move in SendInput's 0..65535 virtual-desktop coordinates.
    fn abs_move(p: (i32, i32)) -> INPUT {
        unsafe {
            let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
            let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
            let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN).max(2);
            let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN).max(2);
            let nx = ((p.0 - vx) as i64 * 65535 / (vw - 1) as i64) as i32;
            let ny = ((p.1 - vy) as i64 * 65535 / (vh - 1) as i64) as i32;
            mouse(nx, ny, 0, MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK)
        }
    }

    pub fn mouse_move(&self, x: u16, y: u16) {
        let p = self.point(x, y);
        self.state.lock().unwrap().pos = p;
        send(&[Self::abs_move(p)]);
    }

    /// Game mode: raw relative motion (games read it as WM_INPUT deltas).
    pub fn mouse_rel(&self, dx: i16, dy: i16) {
        send(&[mouse(dx as i32, dy as i32, 0, MOUSEEVENTF_MOVE)]);
    }

    /// `at_current`: game mode, press where the pointer already is.
    pub fn button(&self, b: u8, down: bool, x: u16, y: u16, at_current: bool) {
        let (flags, data) = match (b, down) {
            (0, true) => (MOUSEEVENTF_LEFTDOWN, 0),
            (0, false) => (MOUSEEVENTF_LEFTUP, 0),
            (1, true) => (MOUSEEVENTF_RIGHTDOWN, 0),
            (1, false) => (MOUSEEVENTF_RIGHTUP, 0),
            (2, true) => (MOUSEEVENTF_MIDDLEDOWN, 0),
            (2, false) => (MOUSEEVENTF_MIDDLEUP, 0),
            (3 | 4, true) => (MOUSEEVENTF_XDOWN, if b == 3 { 1 } else { 2 }),
            (3 | 4, false) => (MOUSEEVENTF_XUP, if b == 3 { 1 } else { 2 }),
            _ => return,
        };
        let mut st = self.state.lock().unwrap();
        let bit = 1u8 << b;
        if down {
            st.buttons |= bit;
        } else {
            st.buttons &= !bit;
        }
        if at_current {
            send(&[mouse(0, 0, data, flags)]);
        } else {
            let p = self.point(x, y);
            st.pos = p;
            send(&[Self::abs_move(p), mouse(0, 0, data, flags)]);
        }
    }

    /// 1/120 notch units; dy > 0 = up (same sign as WHEEL_DELTA), dx > 0 = right.
    pub fn scroll(&self, dx: i16, dy: i16) {
        let mut v = Vec::with_capacity(2);
        if dy != 0 {
            v.push(mouse(0, 0, dy as i32, MOUSEEVENTF_WHEEL));
        }
        if dx != 0 {
            v.push(mouse(0, 0, dx as i32, MOUSEEVENTF_HWHEEL));
        }
        if !v.is_empty() {
            send(&v);
        }
    }

    fn key_input(sc: u16, down: bool) -> INPUT {
        let mut flags = KEYEVENTF_SCANCODE;
        if sc & 0xFF00 == 0xE000 {
            flags |= KEYEVENTF_EXTENDEDKEY;
        }
        if !down {
            flags |= KEYEVENTF_KEYUP;
        }
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT { wVk: VIRTUAL_KEY(0), wScan: sc & 0xFF, dwFlags: flags, time: 0, dwExtraInfo: 0 },
            },
        }
    }

    pub fn key(&self, sc: u16, down: bool) {
        let mut st = self.state.lock().unwrap();
        if down {
            st.keys.insert(sc);
        } else {
            st.keys.remove(&sc);
        }
        // Num Lock (0x45) and Pause (0xE11D) don't survive scancode injection: send them as keys.
        let vk = match sc {
            0x45 => Some((VK_NUMLOCK, KEYEVENTF_EXTENDEDKEY)),
            0xE11D => Some((VK_PAUSE, KEYBD_EVENT_FLAGS(0))),
            _ => None,
        };
        if let Some((vk, ext)) = vk {
            let flags = if down { ext } else { ext | KEYEVENTF_KEYUP };
            let ki = KEYBDINPUT { wVk: vk, wScan: 0, dwFlags: flags, time: 0, dwExtraInfo: 0 };
            send(&[INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki } }]);
            return;
        }
        send(&[Self::key_input(sc, down)]);
    }

    /// Lifts everything the viewer holds (focus lost, disconnect).
    pub fn release_all(&self) {
        let mut st = self.state.lock().unwrap();
        let keys: Vec<u16> = st.keys.drain().collect();
        let mut v: Vec<INPUT> = keys.into_iter().map(|k| Self::key_input(k, false)).collect();
        for b in 0..5u8 {
            if st.buttons & (1 << b) != 0 {
                let (f, d) = match b {
                    0 => (MOUSEEVENTF_LEFTUP, 0),
                    1 => (MOUSEEVENTF_RIGHTUP, 0),
                    2 => (MOUSEEVENTF_MIDDLEUP, 0),
                    3 => (MOUSEEVENTF_XUP, 1),
                    _ => (MOUSEEVENTF_XUP, 2),
                };
                v.push(mouse(0, 0, d, f));
            }
        }
        st.buttons = 0;
        if !v.is_empty() {
            send(&v);
        }
    }
}
