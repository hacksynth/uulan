//! Runtime-loaded GStreamer 1.0 FFI (`libgstreamer-1.0.so.0`, `libgstapp-1.0.so.0`,
//! `libgstvideo-1.0.so.0`, `libgobject-2.0.so.0`, `libglib-2.0.so.0`).
//!
//! Dynamic loading avoids distro SONAME/dev-package mismatches across Ubuntu, Arch Linux,
//! Fedora and AppImage while auto-probing hardware encoders/decoders (VA-API, NVENC/NVDEC,
//! V4L2) with clean software fallback (x264/x265/avdec/openh264).

use anyhow::{anyhow, bail, Result};
use libloading::Library;
use std::ffi::{c_char, c_int, c_uint, c_void, CStr, CString};
use std::sync::OnceLock;

pub const GST_STATE_NULL: c_int = 1;
pub const GST_STATE_PLAYING: c_int = 4;
pub const GST_STATE_CHANGE_FAILURE: c_int = 0;

pub const GST_MAP_READ: c_int = 1 << 0;
pub const GST_MAP_WRITE: c_int = 1 << 1;

/// `GST_MINI_OBJECT_FLAG_LAST (1 << 4) << 9` = `1 << 13`.
pub const GST_BUFFER_FLAG_DELTA_UNIT: c_uint = (1 << 4) << 9;
pub const GST_CLOCK_TIME_NONE: u64 = u64::MAX;
pub const GST_MESSAGE_ERROR: u32 = 1 << 1;

#[repr(C)]
pub struct GError {
    pub domain: u32,
    pub code: c_int,
    pub message: *mut c_char,
}

#[repr(C)]
pub struct GstMiniObject {
    pub gtype: usize,
    pub refcount: c_int,
    pub lockstate: c_int,
    pub flags: c_uint,
    pub copy: *mut c_void,
    pub dispose: *mut c_void,
    pub free: *mut c_void,
    pub priv_uint: c_uint,
    pub priv_pointer: *mut c_void,
}

#[repr(C)]
pub struct GstBuffer {
    pub mini_object: GstMiniObject,
    pub pool: *mut c_void,
    pub pts: u64,
    pub dts: u64,
    pub duration: u64,
    pub offset: u64,
    pub offset_end: u64,
}

#[repr(C)]
pub struct GstMapInfo {
    pub memory: *mut c_void,
    pub flags: c_int,
    pub data: *mut u8,
    pub size: usize,
    pub maxsize: usize,
    pub user_data: [*mut c_void; 4],
    pub _gst_reserved: [*mut c_void; 4],
}

impl Default for GstMapInfo {
    fn default() -> Self {
        GstMapInfo {
            memory: std::ptr::null_mut(),
            flags: 0,
            data: std::ptr::null_mut(),
            size: 0,
            maxsize: 0,
            user_data: [std::ptr::null_mut(); 4],
            _gst_reserved: [std::ptr::null_mut(); 4],
        }
    }
}

pub struct GstApi {
    _gst: Library,
    _app: Library,
    _video: Library,
    _gobj: Library,
    _glib: Library,

    pub gst_init_check: unsafe extern "C" fn(*mut c_int, *mut *mut *mut c_char, *mut *mut GError) -> c_int,
    pub gst_parse_launch: unsafe extern "C" fn(*const c_char, *mut *mut GError) -> *mut c_void,
    pub gst_element_set_state: unsafe extern "C" fn(*mut c_void, c_int) -> c_int,
    pub gst_element_get_state: unsafe extern "C" fn(*mut c_void, *mut c_int, *mut c_int, u64) -> c_int,
    pub gst_bin_get_by_name: unsafe extern "C" fn(*mut c_void, *const c_char) -> *mut c_void,
    pub gst_element_factory_find: unsafe extern "C" fn(*const c_char) -> *mut c_void,
    pub gst_element_send_event: unsafe extern "C" fn(*mut c_void, *mut c_void) -> c_int,
    pub gst_element_get_bus: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
    pub gst_bus_pop_filtered: unsafe extern "C" fn(*mut c_void, u32) -> *mut c_void,
    pub gst_message_parse_error: unsafe extern "C" fn(*mut c_void, *mut *mut GError, *mut *mut c_char),
    pub gst_object_unref: unsafe extern "C" fn(*mut c_void),
    pub gst_mini_object_unref: unsafe extern "C" fn(*mut c_void),
    pub gst_buffer_new_allocate: unsafe extern "C" fn(*mut c_void, usize, *mut c_void) -> *mut GstBuffer,
    pub gst_buffer_map: unsafe extern "C" fn(*mut GstBuffer, *mut GstMapInfo, c_int) -> c_int,
    pub gst_buffer_unmap: unsafe extern "C" fn(*mut GstBuffer, *mut GstMapInfo),
    pub gst_sample_get_buffer: unsafe extern "C" fn(*mut c_void) -> *mut GstBuffer,
    pub gst_sample_get_caps: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
    pub gst_caps_get_structure: unsafe extern "C" fn(*mut c_void, c_uint) -> *mut c_void,
    pub gst_structure_get_int: unsafe extern "C" fn(*mut c_void, *const c_char, *mut c_int) -> c_int,

    pub gst_app_src_push_buffer: unsafe extern "C" fn(*mut c_void, *mut GstBuffer) -> c_int,
    pub gst_app_sink_try_pull_sample: unsafe extern "C" fn(*mut c_void, u64) -> *mut c_void,

    pub gst_video_event_new_downstream_force_key_unit:
        unsafe extern "C" fn(u64, u64, u64, c_int, c_uint) -> *mut c_void,
    pub gst_video_event_new_upstream_force_key_unit:
        unsafe extern "C" fn(u64, c_int, c_uint) -> *mut c_void,

    pub g_object_set: unsafe extern "C" fn(*mut c_void, *const c_char, ...),
    pub g_error_free: unsafe extern "C" fn(*mut GError),
    pub g_free: unsafe extern "C" fn(*mut c_void),
}

// Library handles and C function pointers are thread-safe once loaded.
unsafe impl Send for GstApi {}
unsafe impl Sync for GstApi {}

static API: OnceLock<Result<GstApi, String>> = OnceLock::new();

unsafe fn sym<T: Copy>(lib: &Library, name: &[u8]) -> Result<T> {
    let s = lib.get::<T>(name).map_err(|e| anyhow!("missing GStreamer symbol {:?}: {e}", String::from_utf8_lossy(name)))?;
    Ok(*s)
}

fn load_api() -> Result<GstApi, String> {
    unsafe {
        let gst = Library::new("libgstreamer-1.0.so.0")
            .map_err(|e| format!("无法加载 libgstreamer-1.0.so.0（请安装 gstreamer 与 gst-plugins-base/good/bad/libav）：{e}"))?;
        let app = Library::new("libgstapp-1.0.so.0")
            .map_err(|e| format!("无法加载 libgstapp-1.0.so.0（请安装 gst-plugins-base）：{e}"))?;
        let video = Library::new("libgstvideo-1.0.so.0")
            .map_err(|e| format!("无法加载 libgstvideo-1.0.so.0（请安装 gst-plugins-base）：{e}"))?;
        let gobj = Library::new("libgobject-2.0.so.0")
            .map_err(|e| format!("无法加载 libgobject-2.0.so.0：{e}"))?;
        let glib = Library::new("libglib-2.0.so.0")
            .map_err(|e| format!("无法加载 libglib-2.0.so.0：{e}"))?;

        let init: unsafe extern "C" fn(*mut c_int, *mut *mut *mut c_char, *mut *mut GError) -> c_int =
            sym(&gst, b"gst_init_check\0").map_err(|e| e.to_string())?;
        let g_error_free: unsafe extern "C" fn(*mut GError) = sym(&glib, b"g_error_free\0").map_err(|e| e.to_string())?;

        let mut err: *mut GError = std::ptr::null_mut();
        if init(std::ptr::null_mut(), std::ptr::null_mut(), &mut err) == 0 {
            let msg = take_gerror(err, g_error_free);
            return Err(format!("gst_init_check failed: {msg}"));
        }

        let api = GstApi {
            gst_init_check: init,
            gst_parse_launch: sym(&gst, b"gst_parse_launch\0").map_err(|e| e.to_string())?,
            gst_element_set_state: sym(&gst, b"gst_element_set_state\0").map_err(|e| e.to_string())?,
            gst_element_get_state: sym(&gst, b"gst_element_get_state\0").map_err(|e| e.to_string())?,
            gst_bin_get_by_name: sym(&gst, b"gst_bin_get_by_name\0").map_err(|e| e.to_string())?,
            gst_element_factory_find: sym(&gst, b"gst_element_factory_find\0").map_err(|e| e.to_string())?,
            gst_element_send_event: sym(&gst, b"gst_element_send_event\0").map_err(|e| e.to_string())?,
            gst_element_get_bus: sym(&gst, b"gst_element_get_bus\0").map_err(|e| e.to_string())?,
            gst_bus_pop_filtered: sym(&gst, b"gst_bus_pop_filtered\0").map_err(|e| e.to_string())?,
            gst_message_parse_error: sym(&gst, b"gst_message_parse_error\0").map_err(|e| e.to_string())?,
            gst_object_unref: sym(&gst, b"gst_object_unref\0").map_err(|e| e.to_string())?,
            gst_mini_object_unref: sym(&gst, b"gst_mini_object_unref\0").map_err(|e| e.to_string())?,
            gst_buffer_new_allocate: sym(&gst, b"gst_buffer_new_allocate\0").map_err(|e| e.to_string())?,
            gst_buffer_map: sym(&gst, b"gst_buffer_map\0").map_err(|e| e.to_string())?,
            gst_buffer_unmap: sym(&gst, b"gst_buffer_unmap\0").map_err(|e| e.to_string())?,
            gst_sample_get_buffer: sym(&gst, b"gst_sample_get_buffer\0").map_err(|e| e.to_string())?,
            gst_sample_get_caps: sym(&gst, b"gst_sample_get_caps\0").map_err(|e| e.to_string())?,
            gst_caps_get_structure: sym(&gst, b"gst_caps_get_structure\0").map_err(|e| e.to_string())?,
            gst_structure_get_int: sym(&gst, b"gst_structure_get_int\0").map_err(|e| e.to_string())?,
            gst_app_src_push_buffer: sym(&app, b"gst_app_src_push_buffer\0").map_err(|e| e.to_string())?,
            gst_app_sink_try_pull_sample: sym(&app, b"gst_app_sink_try_pull_sample\0").map_err(|e| e.to_string())?,
            gst_video_event_new_downstream_force_key_unit: sym(
                &video,
                b"gst_video_event_new_downstream_force_key_unit\0",
            )
            .map_err(|e| e.to_string())?,
            gst_video_event_new_upstream_force_key_unit: sym(
                &video,
                b"gst_video_event_new_upstream_force_key_unit\0",
            )
            .map_err(|e| e.to_string())?,
            g_object_set: sym(&gobj, b"g_object_set\0").map_err(|e| e.to_string())?,
            g_error_free,
            g_free: sym(&glib, b"g_free\0").map_err(|e| e.to_string())?,
            _gst: gst,
            _app: app,
            _video: video,
            _gobj: gobj,
            _glib: glib,
        };
        Ok(api)
    }
}

pub fn api() -> Result<&'static GstApi> {
    match API.get_or_init(load_api) {
        Ok(a) => Ok(a),
        Err(e) => Err(anyhow!("{e}")),
    }
}

unsafe fn take_gerror(err: *mut GError, free_fn: unsafe extern "C" fn(*mut GError)) -> String {
    if err.is_null() {
        return "unknown GStreamer error".into();
    }
    let msg = if !(*err).message.is_null() {
        CStr::from_ptr((*err).message).to_string_lossy().into_owned()
    } else {
        format!("code {}", (*err).code)
    };
    free_fn(err);
    msg
}

impl GstApi {
    pub fn has_element(&self, name: &str) -> bool {
        let Ok(c) = CString::new(name) else { return false };
        unsafe {
            let f = (self.gst_element_factory_find)(c.as_ptr());
            if f.is_null() {
                false
            } else {
                (self.gst_object_unref)(f);
                true
            }
        }
    }

    pub fn parse_launch(&self, desc: &str) -> Result<*mut c_void> {
        let c = CString::new(desc)?;
        unsafe {
            let mut err: *mut GError = std::ptr::null_mut();
            let elem = (self.gst_parse_launch)(c.as_ptr(), &mut err);
            if !err.is_null() {
                let msg = take_gerror(err, self.g_error_free);
                if !elem.is_null() {
                    (self.gst_object_unref)(elem);
                }
                bail!("gst_parse_launch({desc}): {msg}");
            }
            if elem.is_null() {
                bail!("gst_parse_launch returned null for: {desc}");
            }
            Ok(elem)
        }
    }

    pub fn bin_get_by_name(&self, bin: *mut c_void, name: &str) -> Option<*mut c_void> {
        let c = CString::new(name).ok()?;
        unsafe {
            let e = (self.gst_bin_get_by_name)(bin, c.as_ptr());
            (!e.is_null()).then_some(e)
        }
    }

    pub fn pop_bus_error(&self, pipeline: *mut c_void) -> Option<String> {
        unsafe {
            let bus = (self.gst_element_get_bus)(pipeline);
            if bus.is_null() {
                return None;
            }
            let msg = (self.gst_bus_pop_filtered)(bus, GST_MESSAGE_ERROR);
            (self.gst_object_unref)(bus);
            if msg.is_null() {
                return None;
            }
            let mut err: *mut GError = std::ptr::null_mut();
            let mut dbg: *mut c_char = std::ptr::null_mut();
            (self.gst_message_parse_error)(msg, &mut err, &mut dbg);
            let text = take_gerror(err, self.g_error_free);
            if !dbg.is_null() {
                (self.g_free)(dbg as *mut c_void);
            }
            (self.gst_mini_object_unref)(msg);
            Some(text)
        }
    }

    pub fn push_bytes(&self, appsrc: *mut c_void, bytes: &[u8], pts_ns: u64) -> Result<()> {
        unsafe {
            let buf = (self.gst_buffer_new_allocate)(std::ptr::null_mut(), bytes.len(), std::ptr::null_mut());
            if buf.is_null() {
                bail!("gst_buffer_new_allocate failed");
            }
            let mut info = GstMapInfo::default();
            if (self.gst_buffer_map)(buf, &mut info, GST_MAP_WRITE) == 0 {
                (self.gst_mini_object_unref)(buf as *mut c_void);
                bail!("gst_buffer_map(WRITE) failed");
            }
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), info.data, bytes.len());
            (self.gst_buffer_unmap)(buf, &mut info);
            (*buf).pts = pts_ns;
            (*buf).dts = GST_CLOCK_TIME_NONE;
            let flow = (self.gst_app_src_push_buffer)(appsrc, buf);
            if flow != 0 {
                bail!("gst_app_src_push_buffer returned flow {flow}");
            }
            Ok(())
        }
    }

    pub fn pull_sample(&self, appsink: *mut c_void, timeout_ns: u64) -> Option<PulledSample> {
        unsafe {
            let sample = (self.gst_app_sink_try_pull_sample)(appsink, timeout_ns);
            if sample.is_null() {
                return None;
            }
            let buf = (self.gst_sample_get_buffer)(sample);
            if buf.is_null() {
                (self.gst_mini_object_unref)(sample);
                return None;
            }
            let mut width = 0i32;
            let mut height = 0i32;
            let caps = (self.gst_sample_get_caps)(sample);
            if !caps.is_null() {
                let s = (self.gst_caps_get_structure)(caps, 0);
                if !s.is_null() {
                    let _ = (self.gst_structure_get_int)(s, b"width\0".as_ptr() as *const c_char, &mut width);
                    let _ = (self.gst_structure_get_int)(s, b"height\0".as_ptr() as *const c_char, &mut height);
                }
            }
            let pts_ns = (*buf).pts;
            let is_key = ((*buf).mini_object.flags & GST_BUFFER_FLAG_DELTA_UNIT) == 0;
            let mut info = GstMapInfo::default();
            if (self.gst_buffer_map)(buf, &mut info, GST_MAP_READ) == 0 {
                (self.gst_mini_object_unref)(sample);
                return None;
            }
            let data = std::slice::from_raw_parts(info.data, info.size).to_vec();
            (self.gst_buffer_unmap)(buf, &mut info);
            (self.gst_mini_object_unref)(sample);
            Some(PulledSample { data, pts_ns, is_key, width: width.max(0) as u32, height: height.max(0) as u32 })
        }
    }

    pub fn force_keyframe(&self, element: *mut c_void) {
        unsafe {
            let ev = (self.gst_video_event_new_downstream_force_key_unit)(
                GST_CLOCK_TIME_NONE,
                GST_CLOCK_TIME_NONE,
                GST_CLOCK_TIME_NONE,
                1,
                0,
            );
            if !ev.is_null() {
                (self.gst_element_send_event)(element, ev);
            }
        }
    }

    pub fn force_keyframe_upstream(&self, sink_or_enc: *mut c_void) {
        unsafe {
            let ev = (self.gst_video_event_new_upstream_force_key_unit)(GST_CLOCK_TIME_NONE, 1, 0);
            if !ev.is_null() {
                (self.gst_element_send_event)(sink_or_enc, ev);
            }
        }
    }

    pub fn set_u32_prop(&self, element: *mut c_void, prop: &str, val: u32) {
        if let Ok(c) = CString::new(prop) {
            unsafe {
                (self.g_object_set)(element, c.as_ptr(), val as c_uint, std::ptr::null::<c_void>());
            }
        }
    }
}

pub struct PulledSample {
    pub data: Vec<u8>,
    pub pts_ns: u64,
    pub is_key: bool,
    pub width: u32,
    pub height: u32,
}

/// Owned GStreamer pipeline with automatic NULL-state teardown on drop.
pub struct Pipeline {
    api: &'static GstApi,
    pub pipeline: *mut c_void,
    pub appsrc: Option<*mut c_void>,
    pub appsink: Option<*mut c_void>,
    pub extra: Option<*mut c_void>,
}

unsafe impl Send for Pipeline {}
unsafe impl Sync for Pipeline {}

impl Pipeline {
    pub fn start(desc: &str, src_name: Option<&str>, sink_name: Option<&str>, extra_name: Option<&str>) -> Result<Self> {
        let api = api()?;
        let pipeline = api.parse_launch(desc)?;
        let appsrc = src_name.and_then(|n| api.bin_get_by_name(pipeline, n));
        let appsink = sink_name.and_then(|n| api.bin_get_by_name(pipeline, n));
        let extra = extra_name.and_then(|n| api.bin_get_by_name(pipeline, n));
        if src_name.is_some() && appsrc.is_none() {
            Self::cleanup(api, pipeline, appsrc, appsink, extra);
            bail!("pipeline missing appsrc element");
        }
        if sink_name.is_some() && appsink.is_none() {
            Self::cleanup(api, pipeline, appsrc, appsink, extra);
            bail!("pipeline missing appsink element");
        }
        unsafe {
            let r = (api.gst_element_set_state)(pipeline, GST_STATE_PLAYING);
            if r == GST_STATE_CHANGE_FAILURE {
                let err = api.pop_bus_error(pipeline).unwrap_or_else(|| "failed to enter PLAYING".into());
                Self::cleanup(api, pipeline, appsrc, appsink, extra);
                bail!("{err}");
            }
            // Wait briefly for state transition to catch immediate hardware init failures.
            let mut st = 0;
            let mut pend = 0;
            let gr = (api.gst_element_get_state)(pipeline, &mut st, &mut pend, 250_000_000);
            if gr == GST_STATE_CHANGE_FAILURE {
                let err = api.pop_bus_error(pipeline).unwrap_or_else(|| "state transition failed".into());
                Self::cleanup(api, pipeline, appsrc, appsink, extra);
                bail!("{err}");
            }
            if let Some(err) = api.pop_bus_error(pipeline) {
                Self::cleanup(api, pipeline, appsrc, appsink, extra);
                bail!("{err}");
            }
        }
        Ok(Pipeline { api, pipeline, appsrc, appsink, extra })
    }

    pub fn api(&self) -> &'static GstApi {
        self.api
    }

    fn cleanup(
        api: &'static GstApi,
        pipeline: *mut c_void,
        appsrc: Option<*mut c_void>,
        appsink: Option<*mut c_void>,
        extra: Option<*mut c_void>,
    ) {
        unsafe {
            (api.gst_element_set_state)(pipeline, GST_STATE_NULL);
            if let Some(e) = extra {
                (api.gst_object_unref)(e);
            }
            if let Some(s) = appsink {
                (api.gst_object_unref)(s);
            }
            if let Some(s) = appsrc {
                (api.gst_object_unref)(s);
            }
            (api.gst_object_unref)(pipeline);
        }
    }
}

impl Drop for Pipeline {
    fn drop(&mut self) {
        Self::cleanup(self.api, self.pipeline, self.appsrc, self.appsink, self.extra);
    }
}

/// Candidate decoders in hardware-first priority order.
pub fn decoder_candidates(hevc: bool) -> &'static [(&'static str, &'static str)] {
    if hevc {
        &[
            ("vah265dec", "VA-API (vah265dec)"),
            ("nvh265dec", "NVDEC (nvh265dec)"),
            ("vaapih265dec", "VA-API (vaapih265dec)"),
            ("v4l2h265dec", "V4L2 (v4l2h265dec)"),
            ("avdec_h265", "FFmpeg SW (avdec_h265)"),
        ]
    } else {
        &[
            ("vah264dec", "VA-API (vah264dec)"),
            ("nvh264dec", "NVDEC (nvh264dec)"),
            ("vaapih264dec", "VA-API (vaapih264dec)"),
            ("v4l2h264dec", "V4L2 (v4l2h264dec)"),
            ("avdec_h264", "FFmpeg SW (avdec_h264)"),
            ("openh264dec", "OpenH264 SW (openh264dec)"),
        ]
    }
}

pub fn hevc_decoder_available() -> bool {
    let Ok(a) = api() else { return false };
    a.has_element("h265parse") && decoder_candidates(true).iter().any(|(elem, _)| a.has_element(elem))
}

#[derive(Clone, Copy)]
pub struct EncoderSpec {
    pub element: &'static str,
    pub label: &'static str,
    /// True if `bitrate` property takes bits/s instead of kbits/s.
    pub bitrate_in_bps: bool,
}

pub fn encoder_candidates(hevc: bool) -> &'static [EncoderSpec] {
    if hevc {
        &[
            EncoderSpec { element: "nvh265enc", label: "NVENC (nvh265enc)", bitrate_in_bps: false },
            EncoderSpec { element: "vah265enc", label: "VA-API (vah265enc)", bitrate_in_bps: false },
            EncoderSpec { element: "vaapih265enc", label: "VA-API (vaapih265enc)", bitrate_in_bps: false },
            EncoderSpec { element: "x265enc", label: "x265 SW (x265enc)", bitrate_in_bps: false },
        ]
    } else {
        &[
            EncoderSpec { element: "nvh264enc", label: "NVENC (nvh264enc)", bitrate_in_bps: false },
            EncoderSpec { element: "vah264enc", label: "VA-API (vah264enc)", bitrate_in_bps: false },
            EncoderSpec { element: "vaapih264enc", label: "VA-API (vaapih264enc)", bitrate_in_bps: false },
            EncoderSpec { element: "x264enc", label: "x264 SW (x264enc)", bitrate_in_bps: false },
            EncoderSpec { element: "openh264enc", label: "OpenH264 SW (openh264enc)", bitrate_in_bps: true },
        ]
    }
}

pub fn encoder_element_desc(spec: EncoderSpec, kbps: u32) -> String {
    let kb = kbps.clamp(2_000, 400_000);
    match spec.element {
        "nvh264enc" => format!(
            "nvh264enc name=enc preset=low-latency-hq rc-mode=cbr zerolatency=true bframes=0 gop-size=60000 bitrate={kb}"
        ),
        "nvh265enc" => format!(
            "nvh265enc name=enc preset=low-latency-hq rc-mode=cbr zerolatency=true bframes=0 gop-size=60000 bitrate={kb}"
        ),
        "vah264enc" => format!("vah264enc name=enc rate-control=cbr bitrate={kb} key-int-max=1024 b-frames=0 target-usage=7"),
        "vah265enc" => format!("vah265enc name=enc rate-control=cbr bitrate={kb} key-int-max=1024 b-frames=0 target-usage=7"),
        "vaapih264enc" => format!("vaapih264enc name=enc rate-control=cbr bitrate={kb} keyframe-period=60000 max-bframes=0"),
        "vaapih265enc" => format!("vaapih265enc name=enc rate-control=cbr bitrate={kb} keyframe-period=60000 max-bframes=0"),
        "x264enc" => format!(
            "x264enc name=enc tune=zerolatency speed-preset=ultrafast bitrate={kb} key-int-max=60000 bframes=0 threads=4"
        ),
        "x265enc" => format!(
            "x265enc name=enc tune=zerolatency speed-preset=ultrafast bitrate={} key-int-max=60000 option-string=\"bframes=0:rc-lookahead=0\"",
            kb.min(102_400)
        ),
        "openh264enc" => format!("openh264enc name=enc bitrate={} gop-size=60000 complexity=low", kb.saturating_mul(1000)),
        other => format!("{other} name=enc"),
    }
}

pub fn describe_codecs() -> Vec<String> {
    let mut out = Vec::new();
    let Ok(a) = api() else {
        out.push("GStreamer not available (install gstreamer + gst-plugins-base/good/bad/ugly/libav)".into());
        return out;
    };
    for (codec, hevc) in [("H.264", false), ("HEVC", true)] {
        let encs: Vec<&str> = encoder_candidates(hevc).iter().filter(|e| a.has_element(e.element)).map(|e| e.label).collect();
        let decs: Vec<&str> = decoder_candidates(hevc).iter().filter(|(e, _)| a.has_element(e)).map(|(_, l)| *l).collect();
        out.push(format!("{codec} encoders: {}", if encs.is_empty() { "none".into() } else { encs.join(", ") }));
        out.push(format!("{codec} decoders: {}", if decs.is_empty() { "none".into() } else { decs.join(", ") }));
    }
    out.push(format!("Wayland PipeWire source: {}", if a.has_element("pipewiresrc") { "available" } else { "missing (gst-plugin-pipewire)" }));
    out
}
