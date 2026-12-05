//! uulan's main window (devices / this computer / settings / about) and tray icon, written
//! once with GPUI for macOS and Windows. The remote-session window itself stays native per
//! platform (lowest latency); this crate only starts sessions and the host through [`Platform`].

mod icon;
#[cfg(target_os = "macos")]
mod mac;
mod state;
mod theme;
#[cfg(any(windows, target_os = "macos"))]
mod tray;
mod view;

use gpui_kit::*;
use uulan_core::session::{SessionCtl, SessionEnd, SessionRequest};
use std::sync::Arc;

/// The app icon's pixels (RGBA, `size`×`size`), for packaging.
pub fn app_icon_rgba(size: u32, badge: bool) -> Vec<u8> {
    icon::rgba(size, badge)
}
pub use state::{parse_target, AppState, Msg, Page, TrayCmd};
pub use theme::{apply as theme_apply, init as theme_init};
pub use view::{apply_theme as view_apply_theme, MainView};

/// What the platform layer provides to the shared UI.
#[derive(Clone)]
pub struct Platform {
    /// This computer's name as other devices see it.
    pub device_name: String,
    /// uulan_core::proto::OS_MAC / OS_WINDOWS.
    pub os: u8,
    /// Whether this machine can decode HEVC (may be slow: called on a background thread).
    pub hevc_available: Arc<dyn Fn() -> bool + Send + Sync>,
    /// Runs one viewer session to the end (called on its own thread).
    pub run_session: Arc<dyn Fn(SessionRequest, SessionCtl) -> SessionEnd + Send + Sync>,
    /// Sharing this computer's screen, if supported here.
    pub host: Option<Arc<dyn HostBackend>>,
    /// In-session commands from the app menu (macOS): "fullscreen", "swap", "stats", "refresh",
    /// "minimize", "close". None where the session window has its own menu (Windows).
    pub session_command: Option<Arc<dyn Fn(&str) + Send + Sync>>,
}

/// A system permission the host needs (macOS: Screen Recording, Accessibility).
#[derive(Clone, Debug)]
pub struct Permission {
    pub name: &'static str,
    pub granted: bool,
    /// What doesn't work without it.
    pub hint: &'static str,
}

/// The platform's host ("允许被控").
pub trait HostBackend: Send + Sync {
    /// Starts listening. `on_status` receives the current viewer ("ip · size · display") or None,
    /// from any thread.
    fn start(&self, port: u16, password: &str, on_status: Box<dyn Fn(Option<String>) + Send + Sync>) -> anyhow::Result<()>;
    /// Stops listening and ends the current session.
    fn stop(&self);
    /// Ends the current session but keeps listening.
    fn disconnect(&self);
    /// Takes effect for the next connection.
    fn set_password(&self, password: &str);
    /// Permissions the host needs and whether they are granted (empty: none needed).
    fn permissions(&self) -> Vec<Permission> {
        Vec::new()
    }
    /// Opens the system settings page for `permissions()[index]`.
    fn open_permission_settings(&self, _index: usize) {}
}

/// How the app starts.
#[derive(Default)]
pub struct Launch {
    /// Connect right away (command line `uulan <host>`).
    pub connect: Option<SessionRequest>,
    /// Start in the tray / menu bar without opening the main window.
    pub background: bool,
}

gpui_kit::assets::icon_assets!(ExtraIcons, [Monitor, ScreenShare, Sun, Moon, SunMoon]);

/// The component icons plus the few extra Lucide icons this UI uses.
pub struct AppAssets;

impl AssetSource for AppAssets {
    fn load(&self, path: &str) -> Result<Option<std::borrow::Cow<'static, [u8]>>> {
        if let Some(bytes) = ExtraIcons.load(path)? {
            return Ok(Some(bytes));
        }
        gpui_kit::assets::Assets.load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut paths = gpui_kit::assets::Assets.list(path)?;
        paths.extend(ExtraIcons.list(path)?);
        paths.sort();
        paths.dedup();
        Ok(paths)
    }
}

/// Runs the GPUI application until the user quits.
pub fn run(platform: Platform, launch: Launch) {
    let app = gpui_kit::application().with_assets(AppAssets);
    // macOS: clicking the Dock icon (or launching again) brings the main window back.
    app.on_reopen(|cx| {
        if let Some(state) = cx.try_global::<StateGlobal>().map(|g| g.0.clone()) {
            view::open_main_window(&state, cx);
        }
    });
    app.run(move |cx| {
        gpui_kit::init(cx);
        theme::init(cx);
        let background = launch.background;
        let state = cx.new(|cx| AppState::new(platform, cx));
        let appearance = state.read(cx).cfg.ui.appearance;
        theme::apply(appearance, cx);
        cx.set_global(StateGlobal(state.clone()));
        state.update(cx, |s, cx| s.startup(launch, cx));
        #[cfg(target_os = "macos")]
        mac::install(&state, cx);
        if !background {
            view::open_main_window(&state, cx);
        }
        #[cfg(any(windows, target_os = "macos"))]
        tray::install(&state, cx);
    });
}

/// The app state, for callbacks that only get `&mut App` (Dock reopen, app menu).
struct StateGlobal(Entity<AppState>);

impl Global for StateGlobal {}
