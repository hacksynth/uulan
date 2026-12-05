//! Light and dark themes for the main window, after Zed's One Light / One Dark: quiet grey
//! surfaces, thin borders, compact text, one blue accent. Follows the system appearance unless
//! the user picked one (设置 › 外观).

use gpui_kit::component::{Theme, ThemeMode, ThemeRegistry};
use gpui_kit::*;
use uulan_core::config::Appearance;

pub const LIGHT: &str = "uulan Light";
pub const DARK: &str = "uulan Dark";

const THEMES: &str = r##"{
  "name": "uulan",
  "author": "uulan",
  "themes": [
    {
      "name": "uulan Dark",
      "mode": "dark",
      "font.size": 14,
      "radius": 6,
      "radius.lg": 8,
      "colors": {
        "background": "#282c33",
        "foreground": "#dce0e5",
        "border": "#363c46",
        "input.border": "#464b57",
        "ring": "#74ade8",
        "caret": "#74ade8",
        "selection.background": "#74ade83d",
        "accent.background": "#363c46",
        "accent.foreground": "#dce0e5",
        "muted.background": "#2f343e",
        "muted.foreground": "#a9afbc",
        "secondary.background": "#2f343e",
        "secondary.hover.background": "#363c46",
        "secondary.active.background": "#454a56",
        "secondary.foreground": "#dce0e5",
        "primary.background": "#3b7dd8",
        "primary.hover.background": "#4789e2",
        "primary.active.background": "#316dc2",
        "primary.foreground": "#ffffff",
        "button.primary.background": "#3b7dd8",
        "button.primary.hover.background": "#4789e2",
        "button.primary.active.background": "#316dc2",
        "button.primary.foreground": "#ffffff",
        "danger.background": "#d07277",
        "danger.hover.background": "#da8287",
        "danger.active.background": "#bf6267",
        "danger.foreground": "#ffffff",
        "button.danger.background": "#b85459",
        "button.danger.hover.background": "#c65f64",
        "button.danger.active.background": "#a64a4f",
        "button.danger.foreground": "#ffffff",
        "success.background": "#a1c181",
        "success.foreground": "#282c33",
        "warning.background": "#dec184",
        "warning.foreground": "#282c33",
        "info.background": "#74ade8",
        "info.foreground": "#282c33",
        "link": "#74ade8",
        "link.hover": "#8fbdee",
        "link.active": "#74ade8",
        "popover.background": "#2f343e",
        "popover.foreground": "#dce0e5",
        "list.background": "#2f343e",
        "list.hover.background": "#363c46",
        "list.active.background": "#74ade826",
        "list.active.border": "#74ade8",
        "list.even.background": "#2f343e",
        "list.head.background": "#2f343e",
        "sidebar.background": "#2f343e",
        "sidebar.foreground": "#dce0e5",
        "sidebar.border": "#363c46",
        "sidebar.accent.background": "#454a56",
        "sidebar.accent.foreground": "#dce0e5",
        "sidebar.primary.background": "#74ade8",
        "sidebar.primary.foreground": "#282c33",
        "title_bar.background": "#3b414d",
        "title_bar.border": "#363c46",
        "status_bar.background": "#3b414d",
        "status_bar.border": "#363c46",
        "window.border": "#464b57",
        "group_box.background": "#2f343e",
        "group_box.foreground": "#dce0e5",
        "switch.background": "#454a56",
        "switch.thumb.background": "#dce0e5",
        "skeleton.background": "#2f343e",
        "scrollbar.background": "#00000000",
        "scrollbar.thumb.background": "#c8ccd44c",
        "scrollbar.thumb.hover.background": "#c8ccd480",
        "tab.background": "#00000000",
        "tab.active.background": "#282c33",
        "tab.active.foreground": "#dce0e5",
        "tab.foreground": "#a9afbc",
        "tab_bar.background": "#2f343e",
        "tab_bar.segmented.background": "#2f343e",
        "overlay": "#00000040",
        "drag.border": "#74ade8",
        "drop_target.background": "#74ade826",
        "base.red": "#d07277",
        "base.green": "#a1c181",
        "base.blue": "#74ade8",
        "base.yellow": "#dec184",
        "base.magenta": "#b477cf",
        "base.cyan": "#6eb4bf"
      }
    },
    {
      "name": "uulan Light",
      "mode": "light",
      "font.size": 14,
      "radius": 6,
      "radius.lg": 8,
      "colors": {
        "background": "#fafafa",
        "foreground": "#242529",
        "border": "#dfdfe0",
        "input.border": "#c9c9ca",
        "ring": "#5c78e2",
        "caret": "#5c78e2",
        "selection.background": "#5c78e23d",
        "accent.background": "#dfdfe0",
        "accent.foreground": "#242529",
        "muted.background": "#ebebec",
        "muted.foreground": "#58585a",
        "secondary.background": "#ebebec",
        "secondary.hover.background": "#dfdfe0",
        "secondary.active.background": "#cacaca",
        "secondary.foreground": "#242529",
        "primary.background": "#4a6ad8",
        "primary.hover.background": "#5c78e2",
        "primary.active.background": "#3d5cc8",
        "primary.foreground": "#ffffff",
        "button.primary.background": "#4a6ad8",
        "button.primary.hover.background": "#5c78e2",
        "button.primary.active.background": "#3d5cc8",
        "button.primary.foreground": "#ffffff",
        "danger.background": "#d36151",
        "danger.hover.background": "#dc7062",
        "danger.active.background": "#c25343",
        "danger.foreground": "#ffffff",
        "button.danger.background": "#d36151",
        "button.danger.hover.background": "#dc7062",
        "button.danger.active.background": "#c25343",
        "button.danger.foreground": "#ffffff",
        "success.background": "#669f59",
        "success.foreground": "#ffffff",
        "warning.background": "#a48819",
        "warning.foreground": "#ffffff",
        "info.background": "#5c78e2",
        "info.foreground": "#ffffff",
        "link": "#4a6ad8",
        "link.hover": "#5c78e2",
        "link.active": "#3d5cc8",
        "popover.background": "#ffffff",
        "popover.foreground": "#242529",
        "list.background": "#ffffff",
        "list.hover.background": "#ebebec",
        "list.active.background": "#5c78e21f",
        "list.active.border": "#5c78e2",
        "list.even.background": "#ffffff",
        "list.head.background": "#ffffff",
        "sidebar.background": "#ebebec",
        "sidebar.foreground": "#242529",
        "sidebar.border": "#dfdfe0",
        "sidebar.accent.background": "#d6d6d8",
        "sidebar.accent.foreground": "#242529",
        "sidebar.primary.background": "#5c78e2",
        "sidebar.primary.foreground": "#ffffff",
        "title_bar.background": "#dcdcdd",
        "title_bar.border": "#c9c9ca",
        "status_bar.background": "#dcdcdd",
        "status_bar.border": "#c9c9ca",
        "window.border": "#c9c9ca",
        "group_box.background": "#ffffff",
        "group_box.foreground": "#242529",
        "switch.background": "#cacaca",
        "switch.thumb.background": "#ffffff",
        "skeleton.background": "#ebebec",
        "scrollbar.background": "#00000000",
        "scrollbar.thumb.background": "#24252933",
        "scrollbar.thumb.hover.background": "#24252960",
        "tab.background": "#00000000",
        "tab.active.background": "#fafafa",
        "tab.active.foreground": "#242529",
        "tab.foreground": "#58585a",
        "tab_bar.background": "#ebebec",
        "tab_bar.segmented.background": "#ebebec",
        "overlay": "#00000026",
        "drag.border": "#5c78e2",
        "drop_target.background": "#5c78e21f",
        "base.red": "#d36151",
        "base.green": "#669f59",
        "base.blue": "#5c78e2",
        "base.yellow": "#a48819",
        "base.magenta": "#994cc3",
        "base.cyan": "#3a82b7"
      }
    }
  ]
}"##;

/// Registers the two themes as the light and dark ones. Call once, after `gpui_kit::init`.
pub fn init(cx: &mut App) {
    let registry = ThemeRegistry::global_mut(cx);
    if let Err(e) = registry.load_themes_from_str(THEMES) {
        eprintln!("theme: {e:#}");
        return;
    }
    let light = registry.themes().get(LIGHT).cloned();
    let dark = registry.themes().get(DARK).cloned();
    if !cx.has_global::<Theme>() {
        Theme::change(ThemeMode::Dark, None, cx);
    }
    let theme = Theme::global_mut(cx);
    if let Some(t) = light {
        theme.light_theme = t;
    }
    if let Some(t) = dark {
        theme.dark_theme = t;
    }
}

/// Switches to the theme for `appearance`; with `System`, the system's current one.
pub fn apply(appearance: Appearance, cx: &mut App) {
    appearance.set_current();
    // macOS: NSApp.appearance, so the native window frames and the session window's toolbar
    // follow the same choice; None goes back to following the system.
    cx.set_window_appearance(match appearance {
        Appearance::System => None,
        Appearance::Light => Some(WindowAppearance::Light),
        Appearance::Dark => Some(WindowAppearance::Dark),
    });
    let mode = match appearance {
        Appearance::System => ThemeMode::from(cx.window_appearance()),
        Appearance::Light => ThemeMode::Light,
        Appearance::Dark => ThemeMode::Dark,
    };
    Theme::change(mode, None, cx);
}

