//! Linux host cursor shape streaming via X11 XFixes (`x11rb::protocol::xfixes`).
//! Sends T_CURSOR_SHAPE on a new cursor serial and T_CURSOR_SET when reusing a previously sent shape.

use crate::proto::{Writer, T_CURSOR_SET, T_CURSOR_SHAPE};
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::time::Duration;
use x11rb::protocol::xfixes::ConnectionExt as _;

pub fn run<F>(stop: &AtomicBool, _scale: &AtomicU32, mut send: F)
where
    F: FnMut(u8, Vec<u8>),
{
    let Ok((conn, _)) = x11rb::connect(None) else {
        return;
    };
    if conn.xfixes_query_version(4, 0).and_then(|c| c.reply().map_err(Into::into)).is_err() {
        return;
    }

    let mut sent_ids: HashSet<u32> = HashSet::new();
    let mut last_id: u32 = 0;

    while !stop.load(Relaxed) {
        if let Ok(cookie) = conn.xfixes_get_cursor_image() {
            if let Ok(img) = cookie.reply() {
                let id = img.cursor_serial;
                if id != 0 && id != last_id {
                    last_id = id;
                    if sent_ids.contains(&id) {
                        let mut w = Writer::with_capacity(4);
                        w.u32(id);
                        send(T_CURSOR_SET, w.0);
                    } else if img.width > 0 && img.height > 0 && img.width <= 128 && img.height <= 128 {
                        // XFixes returns premultiplied ARGB u32 pixels (0xAARRGGBB); convert to
                        // unpremultiplied BGRA bytes per PROTOCOL.md.
                        let mut w = Writer::with_capacity(12 + img.cursor_image.len() * 4);
                        w.u32(id).u16(img.xhot).u16(img.yhot).u16(img.width).u16(img.height);
                        for &px in &img.cursor_image {
                            let a = ((px >> 24) & 0xFF) as u8;
                            let mut r = ((px >> 16) & 0xFF) as u8;
                            let mut g = ((px >> 8) & 0xFF) as u8;
                            let mut b = (px & 0xFF) as u8;
                            if a > 0 && a < 255 {
                                let a32 = a as u32;
                                r = ((r as u32 * 255) / a32).min(255) as u8;
                                g = ((g as u32 * 255) / a32).min(255) as u8;
                                b = ((b as u32 * 255) / a32).min(255) as u8;
                            }
                            w.bytes(&[b, g, r, a]);
                        }
                        if sent_ids.len() >= 128 {
                            sent_ids.clear();
                        }
                        sent_ids.insert(id);
                        send(T_CURSOR_SHAPE, w.0);
                    }
                }
            }
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}
