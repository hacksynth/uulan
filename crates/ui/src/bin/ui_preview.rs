//! Renders every page of the main window offscreen (macOS Metal) and saves PNGs, so the UI can
//! be checked without opening a window:
//!   cargo run -p uulan-ui --features preview --bin ui-preview -- OUT_DIR

use gpui_kit::test::TestWindowExt;
use gpui_kit::*;
use uulan_core::config::{Appearance, Config, SavedHost};
use uulan_core::discovery::Found;
use uulan_core::proto::{DisplayInfo, OS_MAC, OS_WINDOWS};
use uulan_ui::{AppState, MainView, Page, Platform};
use std::sync::Arc;

fn main() {
    let out = std::env::args().nth(1).unwrap_or_else(|| ".".into());
    let mut cx = HeadlessAppContext::with_platform(
        gpui_kit::platform::current_platform(true).text_system(),
        Arc::new(uulan_ui::AppAssets),
        gpui_kit::platform::current_headless_renderer,
    );
    cx.update(|cx| {
        gpui_kit::init(cx);
        uulan_ui::theme_init(cx);
    });
    let platform = Platform {
        device_name: "DESKTOP-PC".into(),
        os: OS_WINDOWS,
        hevc_available: Arc::new(|| true),
        run_session: Arc::new(|req, _| uulan_core::session::SessionEnd {
            settings: req.settings,
            display_id: 0,
            host_name: None,
            displays: Vec::new(),
            host_os: None,
            error: None,
        }),
        host: Some(Arc::new(FakeHost)),
        session_command: None,
    };
    let mut cfg = Config::default();
    cfg.host.password = "735102".into();
    cfg.hosts.push(SavedHost {
        addr: "192.168.1.20".into(),
        port: 47800,
        name: "studio-mac".into(),
        password: "246810".into(),
        display_id: 1,
        last_used: 0,
        os: Some(OS_MAC),
    });
    cfg.hosts.push(SavedHost {
        addr: "192.168.1.30".into(),
        port: 47800,
        name: "LAPTOP-7".into(),
        os: Some(OS_WINDOWS),
        ..Default::default()
    });
    let found = vec![Found {
        addr: "192.168.1.20".parse().unwrap(),
        port: 47800,
        version: 2,
        name: "studio-mac".into(),
        displays: vec![
            DisplayInfo { id: 1, width: 3840, height: 2160, main: true, name: "LG UltraFine".into() },
            DisplayInfo { id: 2, width: 2560, height: 1440, main: false, name: "DELL U2720Q".into() },
        ],
        via: "有线",
        mac_via: "有线",
        os: OS_MAC,
    }];
    let state = cx.update(|cx| cx.new(|cx| AppState::new_offline(platform, cfg, found, cx)));
    let (handle, _) = cx
        .update(|cx| {
            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds {
                        origin: Default::default(),
                        size: size(px(1000.), px(720.)),
                    })),
                    focus: false,
                    show: false,
                    ..Default::default()
                },
                cx,
                |window, cx| cx.new(|cx| MainView::new(state.clone(), window, cx)),
            )
        })
        .expect("open window");
    for (appearance, mode) in [(Appearance::Dark, "dark"), (Appearance::Light, "light")] {
    cx.update(|cx| uulan_ui::theme_apply(appearance, cx));
    for (page, name) in [(Page::Devices, "devices"), (Page::Host, "host"), (Page::Settings, "settings"), (Page::About, "about")] {
        cx.update(|cx| state.update(cx, |s, cx| {
            s.cfg.ui.appearance = appearance;
            s.page = page;
            if page == Page::Host {
                s.host_on = true;
                s.host_peer = Some("192.168.1.20 · 2560×1440 · DELL".into());
            }
            cx.notify();
        }));
        cx.run_until_parked();
        cx.update_window(handle, |_, window, cx| window.render_frame(cx)).unwrap();
        let img = cx.capture_screenshot(handle).expect("offscreen rendering");
        let path = format!("{out}/ui-{name}-{mode}.png");
        img.save(&path).expect("save png");
        println!("{path}");
    }
    }

    // Regression: "打开 uulan" from the tray / menu bar after the window was closed (or
    // when started with --background) used to build the window inside an AppState update and
    // panic ("cannot read AppState while it is already being updated").
    cx.update_window(handle, |_, window, _| window.remove_window()).unwrap();
    cx.run_until_parked();
    let tx = cx.update(|cx| state.read(cx).sender());
    tx.unbounded_send(uulan_ui::Msg::Tray(uulan_ui::TrayCmd::ShowWindow)).unwrap();
    cx.run_until_parked();
    let reopened = cx.update(|cx| cx.windows().iter().any(|w| w.downcast::<gpui_kit::base::Root>().is_some()));
    assert!(reopened, "tray ShowWindow did not open the main window");
    println!("tray reopen: ok");
}

struct FakeHost;
impl uulan_ui::HostBackend for FakeHost {
    fn start(&self, _: u16, _: &str, _: Box<dyn Fn(Option<String>) + Send + Sync>) -> anyhow::Result<()> {
        Ok(())
    }
    fn stop(&self) {}
    fn disconnect(&self) {}
    fn set_password(&self, _: &str) {}
    fn permissions(&self) -> Vec<uulan_ui::Permission> {
        vec![
            uulan_ui::Permission { name: "屏幕录制", granted: true, hint: "对方看不到这台 Mac 的画面" },
            uulan_ui::Permission { name: "辅助功能", granted: false, hint: "对方的键盘和鼠标操作无效" },
        ]
    }
}
