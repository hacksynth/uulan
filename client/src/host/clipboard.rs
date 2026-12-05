//! Clipboard sync on the host: a message-only window listens for clipboard changes (and owns
//! what we write, which SetClipboardData requires).

use crate::win::clipboard::{get_text, sequence, set_text};
use std::cell::RefCell;
use std::sync::atomic::{AtomicIsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use windows::core::w;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::DataExchange::AddClipboardFormatListener;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;

const WM_SET_TEXT: u32 = WM_APP + 1;
/// Larger texts are not synced (a TCP message is capped at 1 MiB).
const MAX_BYTES: usize = 900 * 1024;

#[derive(Default)]
pub struct Clipboard {
    hwnd: AtomicIsize,
    pending: Mutex<Option<String>>,
}

struct State {
    send: Box<dyn Fn(String)>,
    own_seq: u32,
    shared: Arc<Clipboard>,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

impl Clipboard {
    /// Text from the viewer.
    pub fn apply(&self, text: String) {
        *self.pending.lock().unwrap() = Some(text);
        let h = self.hwnd.load(Relaxed);
        if h != 0 {
            unsafe {
                let _ = PostMessageW(HWND(h as *mut _), WM_SET_TEXT, WPARAM(0), LPARAM(0));
            }
        }
    }

    pub fn stop(&self) {
        let h = self.hwnd.swap(0, Relaxed);
        if h != 0 {
            unsafe {
                let _ = PostMessageW(HWND(h as *mut _), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
        }
    }
}

/// Starts the clipboard thread; `send` gets this PC's new clipboard text.
pub fn start(send: impl Fn(String) + Send + 'static) -> Arc<Clipboard> {
    let shared = Arc::new(Clipboard::default());
    let s2 = shared.clone();
    let _ = std::thread::Builder::new().name("host-clipboard".into()).spawn(move || unsafe {
        let class = w!("uulan.host.clipboard");
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let wc = WNDCLASSW { lpfnWndProc: Some(wndproc), hInstance: hinst.into(), lpszClassName: class, ..Default::default() };
        RegisterClassW(&wc);
        let Ok(hwnd) = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            w!(""),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            HWND_MESSAGE,
            None,
            hinst,
            None,
        ) else {
            super::log("clipboard: no message window");
            return;
        };
        STATE.with(|st| {
            *st.borrow_mut() = Some(State { send: Box::new(send), own_seq: sequence(), shared: s2.clone() })
        });
        s2.hwnd.store(hwnd.0 as isize, Relaxed);
        let _ = AddClipboardFormatListener(hwnd);
        // Text that arrived before the window existed.
        if s2.pending.lock().unwrap().is_some() {
            let _ = PostMessageW(hwnd, WM_SET_TEXT, WPARAM(0), LPARAM(0));
        }
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            DispatchMessageW(&msg);
        }
        STATE.with(|st| *st.borrow_mut() = None);
    });
    shared
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_CLIPBOARDUPDATE => {
            STATE.with(|st| {
                if let Some(s) = st.borrow().as_ref() {
                    if sequence() != s.own_seq {
                        if let Some(t) = get_text(hwnd).filter(|t| !t.is_empty() && t.len() <= MAX_BYTES) {
                            (s.send)(t);
                        }
                    }
                }
            });
            LRESULT(0)
        }
        WM_SET_TEXT => {
            STATE.with(|st| {
                if let Some(s) = st.borrow_mut().as_mut() {
                    let text = s.shared.pending.lock().unwrap().take();
                    if let Some(seq) = text.and_then(|t| set_text(hwnd, &t)) {
                        s.own_seq = seq;
                    }
                }
            });
            LRESULT(0)
        }
        WM_CLOSE => {
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}
