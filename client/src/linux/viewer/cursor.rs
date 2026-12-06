//! Local hardware cursor manager for the Linux X11 viewer using XRender (`CreateCursor`).
//! Receives BGRA cursor shapes from the host (T_CURSOR_SHAPE / T_CURSOR_SET) and applies
//! them directly to the X11 window for zero-latency pointer motion.

use std::collections::HashMap;
use x11rb::connection::Connection;
use x11rb::protocol::render::{self, ConnectionExt as _, CreatePictureAux, PictFormat, PictType};
use x11rb::protocol::xproto::{
    ChangeWindowAttributesAux, ConnectionExt as _, CreateGCAux, Cursor, ImageFormat, Window,
};
use x11rb::rust_connection::RustConnection;

pub struct CursorManager {
    argb32: Option<PictFormat>,
    cache: HashMap<u32, Cursor>,
    blank: Option<Cursor>,
    current: Option<Cursor>,
}

impl CursorManager {
    pub fn new(conn: &RustConnection, win: Window) -> Self {
        let argb32 = find_argb32_format(conn);
        let mut mgr = CursorManager { argb32, cache: HashMap::new(), blank: None, current: None };
        mgr.blank = mgr.create_cursor(conn, win, 1, 1, 0, 0, &[0, 0, 0, 0]);
        mgr
    }

    pub fn set_shape(&mut self, conn: &RustConnection, win: Window, id: u32, hot_x: u16, hot_y: u16, w: u16, h: u16, bgra: &[u8]) {
        if let Some(&c) = self.cache.get(&id) {
            self.current = Some(c);
            return;
        }
        if w == 0 || h == 0 || w > 128 || h > 128 || bgra.len() < (w as usize * h as usize * 4) {
            return;
        }
        if self.cache.len() >= 128 {
            for (_, old) in self.cache.drain() {
                let _ = conn.free_cursor(old);
            }
        }
        if let Some(c) = self.create_cursor(conn, win, w, h, hot_x.min(w - 1), hot_y.min(h - 1), bgra) {
            self.cache.insert(id, c);
            self.current = Some(c);
        }
    }

    pub fn select(&mut self, id: u32) {
        if let Some(&c) = self.cache.get(&id) {
            self.current = Some(c);
        }
    }

    pub fn apply(&self, conn: &RustConnection, win: Window, hidden: bool) {
        let cursor = if hidden {
            self.blank.unwrap_or(x11rb::NONE)
        } else {
            self.current.unwrap_or(x11rb::NONE)
        };
        let _ = conn.change_window_attributes(win, &ChangeWindowAttributesAux::new().cursor(cursor));
        let _ = conn.flush();
    }

    pub fn destroy(&mut self, conn: &RustConnection) {
        for (_, c) in self.cache.drain() {
            let _ = conn.free_cursor(c);
        }
        if let Some(c) = self.blank.take() {
            let _ = conn.free_cursor(c);
        }
    }

    fn create_cursor(
        &self,
        conn: &RustConnection,
        win: Window,
        w: u16,
        h: u16,
        hot_x: u16,
        hot_y: u16,
        bgra: &[u8],
    ) -> Option<Cursor> {
        let fmt = self.argb32?;
        // XRender ARGB32 expects premultiplied little-endian BGRA bytes on LE CPUs.
        let mut premul = vec![0u8; w as usize * h as usize * 4];
        for (dst, src) in premul.chunks_exact_mut(4).zip(bgra.chunks_exact(4)) {
            let a = src[3] as u32;
            dst[0] = ((src[0] as u32 * a + 127) / 255) as u8;
            dst[1] = ((src[1] as u32 * a + 127) / 255) as u8;
            dst[2] = ((src[2] as u32 * a + 127) / 255) as u8;
            dst[3] = src[3];
        }

        let pix = conn.generate_id().ok()?;
        let gc = conn.generate_id().ok()?;
        let pic = conn.generate_id().ok()?;
        let cid = conn.generate_id().ok()?;

        conn.create_pixmap(32, pix, win, w, h).ok()?;
        conn.create_gc(gc, pix, &CreateGCAux::new()).ok()?;
        let _ = conn.put_image(ImageFormat::Z_PIXMAP, pix, gc, w, h, 0, 0, 0, 32, &premul);
        let _ = conn.render_create_picture(pic, pix, fmt, &CreatePictureAux::new());
        let _ = conn.render_create_cursor(cid, pic, hot_x, hot_y);
        let _ = conn.render_free_picture(pic);
        let _ = conn.free_gc(gc);
        let _ = conn.free_pixmap(pix);
        let _ = conn.flush();
        Some(cid)
    }
}

fn find_argb32_format(conn: &RustConnection) -> Option<PictFormat> {
    let reply = conn.render_query_pict_formats().ok()?.reply().ok()?;
    for f in reply.formats {
        if f.type_ == PictType::DIRECT
            && f.depth == 32
            && f.direct.alpha_shift == 24
            && f.direct.alpha_mask == 0xff
            && f.direct.red_shift == 16
            && f.direct.red_mask == 0xff
            && f.direct.green_shift == 8
            && f.direct.green_mask == 0xff
            && f.direct.blue_shift == 0
            && f.direct.blue_mask == 0xff
        {
            return Some(f.id);
        }
    }
    let _ = render::PictStandard::ARGB32;
    None
}
