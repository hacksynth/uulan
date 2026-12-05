//! macOS only: the app menu (uulan / 远程 / 窗口) and the Dock icon, which is shown while a
//! window is open (the main window or a session) and hidden when uulan is only in the menu
//! bar, like the old Swift host.

use crate::state::AppState;
use gpui_kit::*;

actions!(
    uulan,
    [
        OpenMain,
        HideApp,
        HideOthers,
        ShowAll,
        Quit,
        CloseWindow,
        Minimize,
        SessionFullscreen,
        SessionGame,
        SessionSwap,
        SessionStats,
        SessionToolbar,
        SessionMenu,
        SessionRefresh,
        SessionMinimize,
        SessionDisconnect,
    ]
);

pub fn install(state: &Entity<AppState>, cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("cmd-q", Quit, None),
        KeyBinding::new("cmd-h", HideApp, None),
        KeyBinding::new("alt-cmd-h", HideOthers, None),
        KeyBinding::new("cmd-w", CloseWindow, None),
        KeyBinding::new("cmd-m", Minimize, None),
        KeyBinding::new("cmd-0", OpenMain, None),
        // Same 7 keys as inside the session window (handled there by the viewer itself;
        // GPUI only fires these when a GPUI window is focused or clicked from the app menu).
        KeyBinding::new("ctrl-alt-shift-f", SessionFullscreen, None),
        KeyBinding::new("ctrl-alt-shift-g", SessionGame, None),
        KeyBinding::new("ctrl-alt-shift-o", SessionMenu, None),
        KeyBinding::new("ctrl-alt-shift-t", SessionToolbar, None),
        KeyBinding::new("ctrl-alt-shift-s", SessionStats, None),
        KeyBinding::new("ctrl-alt-shift-m", SessionMinimize, None),
        KeyBinding::new("ctrl-alt-shift-q", SessionDisconnect, None),
    ]);

    let st = state.clone();
    cx.on_action(move |_: &OpenMain, cx| crate::view::open_main_window(&st, cx));
    cx.on_action(|_: &HideApp, cx| cx.hide());
    cx.on_action(|_: &HideOthers, cx| cx.hide_other_apps());
    cx.on_action(|_: &ShowAll, cx| cx.unhide_other_apps());
    let st = state.clone();
    cx.on_action(move |_: &Quit, cx| st.update(cx, |s, cx| s.quit(cx)));
    // With a GPUI window in front these go to it; with a session window in front, to the viewer.
    cx.on_action(|_: &CloseWindow, cx| {
        if let Some(w) = cx.active_window() {
            let _ = w.update(cx, |_, window, _| window.remove_window());
        } else {
            session(cx, "close");
        }
    });
    cx.on_action(|_: &Minimize, cx| {
        if let Some(w) = cx.active_window() {
            let _ = w.update(cx, |_, window, _| window.minimize_window());
        } else {
            session(cx, "minimize");
        }
    });
    cx.on_action(|_: &SessionFullscreen, cx| session(cx, "fullscreen"));
    cx.on_action(|_: &SessionGame, cx| session(cx, "game"));
    cx.on_action(|_: &SessionSwap, cx| session(cx, "swap"));
    cx.on_action(|_: &SessionStats, cx| session(cx, "stats"));
    cx.on_action(|_: &SessionToolbar, cx| session(cx, "toolbar"));
    cx.on_action(|_: &SessionMenu, cx| session(cx, "menu_full"));
    cx.on_action(|_: &SessionRefresh, cx| session(cx, "refresh"));
    cx.on_action(|_: &SessionMinimize, cx| session(cx, "minimize"));
    let st = state.clone();
    cx.on_action(move |_: &SessionDisconnect, cx| st.update(cx, |s, _| s.stop_session()));

    set_menus(false, cx);
    // Until a window opens (started with --background): menu bar only, no Dock icon.
    if !main_window_open(cx) {
        cx.set_activation_policy(ActivationPolicy::Accessory);
    }

    // Dock icon and 远程 menu follow the windows and the session.
    let mut last: Option<(bool, bool)> = None;
    cx.observe(state, move |state, cx| {
        let in_session = state.read(cx).running.is_some();
        let regular = in_session || main_window_open(cx);
        if last != Some((regular, in_session)) {
            last = Some((regular, in_session));
            cx.set_activation_policy(if regular { ActivationPolicy::Regular } else { ActivationPolicy::Accessory });
            set_menus(in_session, cx);
        }
    })
    .detach();
    let st = state.clone();
    cx.on_window_closed(move |cx, _| {
        // Closed to the menu bar: drop the Dock icon unless a session window is still up.
        if !main_window_open(cx) && st.read(cx).running.is_none() {
            cx.set_activation_policy(ActivationPolicy::Accessory);
        }
    })
    .detach();
}

fn main_window_open(cx: &App) -> bool {
    cx.windows().iter().any(|w| w.downcast::<gpui_kit::base::Root>().is_some())
}

fn session(cx: &mut App, cmd: &str) {
    let f = cx.try_global::<crate::StateGlobal>().and_then(|g| g.0.read(cx).platform.session_command.clone());
    if let Some(f) = f {
        f(cmd);
    }
}

fn set_menus(in_session: bool, cx: &mut App) {
    let off = !in_session;
    cx.set_menus([
        Menu::new("uulan").items([
            MenuItem::action("打开主窗口", OpenMain),
            MenuItem::separator(),
            MenuItem::action("隐藏 uulan", HideApp),
            MenuItem::action("隐藏其他", HideOthers),
            MenuItem::action("全部显示", ShowAll),
            MenuItem::separator(),
            MenuItem::action("退出 uulan", Quit),
        ]),
        Menu::new("远程").items([
            MenuItem::action("全屏", SessionFullscreen).disabled(off),
            MenuItem::action("游戏模式（锁定鼠标）", SessionGame).disabled(off),
            MenuItem::action("交换 ⌘ 与 Control", SessionSwap).disabled(off),
            MenuItem::action("显示统计", SessionStats).disabled(off),
            MenuItem::action("全屏时显示贴边工具条", SessionToolbar).disabled(off),
            MenuItem::separator(),
            MenuItem::action("打开会话菜单", SessionMenu).disabled(off),
            MenuItem::action("刷新画面", SessionRefresh).disabled(off),
            MenuItem::separator(),
            MenuItem::action("最小化", SessionMinimize).disabled(off),
            MenuItem::action("断开连接", SessionDisconnect).disabled(off),
        ]),
        Menu::new("窗口").items([MenuItem::action("最小化", Minimize), MenuItem::action("关闭窗口", CloseWindow)]),
    ]);
}
