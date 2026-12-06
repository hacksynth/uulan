//! The in-session toolbar, menus, hotkeys and key combos, defined once for both viewers
//! (UI_SPEC.md). Windows (client/src/win) draws them with Win32, the Mac viewer with AppKit
//! (the Mac glue sends `to_json` of these to the Swift side). Command ids are stable: Windows
//! uses them as menu ids, the Mac viewer as NSMenuItem tags and in its events.

use crate::config::{CodecPref, Quality, Resolution, Settings, FPS_CHOICES};
use crate::net::SessionInfo;
use crate::proto::{DisplayInfo, OS_LINUX, OS_MAC, OS_WINDOWS};
use serde_json::{json, Value};

/// Which viewer draws the UI: labels and shortcut texts differ a little.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Viewer {
    Windows,
    Mac,
    Linux,
}

impl Viewer {
    fn os(self) -> u8 {
        match self {
            Viewer::Windows => OS_WINDOWS,
            Viewer::Mac => OS_MAC,
            Viewer::Linux => OS_LINUX,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cmd {
    /// Index into the host's display list.
    Display(usize),
    Resolution(Resolution),
    Fps(u16),
    Quality(Quality),
    Codec(CodecPref),
    Fullscreen,
    Game,
    Audio,
    Clipboard,
    CursorInVideo,
    SwapCtrlCmd,
    Vsync,
    Stats,
    Toolbar,
    /// Index into `combos(host_os)`.
    Combo(usize),
    Refresh,
    Minimize,
    Disconnect,
}

const ID_DISPLAY: u32 = 1000;
const ID_RES: u32 = 1100;
const ID_FPS: u32 = 1200;
const ID_QUALITY: u32 = 1300;
const ID_CODEC: u32 = 1400;
const ID_COMBO: u32 = 1600;

impl Cmd {
    pub fn id(self) -> u32 {
        let pos = |list: &[_], x| list.iter().position(|y| *y == x).unwrap_or(0) as u32;
        match self {
            Cmd::Display(k) => ID_DISPLAY + k as u32,
            Cmd::Resolution(r) => ID_RES + Resolution::ALL.iter().position(|x| *x == r).unwrap_or(0) as u32,
            Cmd::Fps(f) => ID_FPS + pos(&FPS_CHOICES, f),
            Cmd::Quality(q) => ID_QUALITY + Quality::ALL.iter().position(|x| *x == q).unwrap_or(0) as u32,
            Cmd::Codec(c) => ID_CODEC + CodecPref::ALL.iter().position(|x| *x == c).unwrap_or(0) as u32,
            Cmd::Fullscreen => 1500,
            Cmd::Game => 1501,
            Cmd::Audio => 1502,
            Cmd::Clipboard => 1503,
            Cmd::CursorInVideo => 1504,
            Cmd::SwapCtrlCmd => 1505,
            Cmd::Vsync => 1506,
            Cmd::Stats => 1507,
            Cmd::Toolbar => 1508,
            Cmd::Combo(k) => ID_COMBO + k as u32,
            Cmd::Minimize => 1700,
            Cmd::Disconnect => 1701,
            Cmd::Refresh => 1702,
        }
    }

    pub fn from_id(id: u32) -> Option<Cmd> {
        let at = |base: u32, n: usize| (base..base + n as u32).contains(&id).then(|| (id - base) as usize);
        Some(match id {
            _ if at(ID_DISPLAY, 100).is_some() => Cmd::Display(at(ID_DISPLAY, 100)?),
            _ if at(ID_RES, Resolution::ALL.len()).is_some() => Cmd::Resolution(Resolution::ALL[at(ID_RES, Resolution::ALL.len())?]),
            _ if at(ID_FPS, FPS_CHOICES.len()).is_some() => Cmd::Fps(FPS_CHOICES[at(ID_FPS, FPS_CHOICES.len())?]),
            _ if at(ID_QUALITY, Quality::ALL.len()).is_some() => Cmd::Quality(Quality::ALL[at(ID_QUALITY, Quality::ALL.len())?]),
            _ if at(ID_CODEC, CodecPref::ALL.len()).is_some() => Cmd::Codec(CodecPref::ALL[at(ID_CODEC, CodecPref::ALL.len())?]),
            1500 => Cmd::Fullscreen,
            1501 => Cmd::Game,
            1502 => Cmd::Audio,
            1503 => Cmd::Clipboard,
            1504 => Cmd::CursorInVideo,
            1505 => Cmd::SwapCtrlCmd,
            1506 => Cmd::Vsync,
            1507 => Cmd::Stats,
            1508 => Cmd::Toolbar,
            _ if at(ID_COMBO, 100).is_some() => Cmd::Combo(at(ID_COMBO, 100)?),
            1700 => Cmd::Minimize,
            1701 => Cmd::Disconnect,
            1702 => Cmd::Refresh,
            _ => return None,
        })
    }

    /// The hotkey letter (with Ctrl+Alt+Shift / ⌃⌥⇧) that runs this command.
    pub fn hotkey(self) -> Option<char> {
        HOTKEYS.iter().find(|(_, a)| *a == Action::Cmd(self)).map(|(k, _)| *k)
    }
}

/// What a hotkey does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Cmd(Cmd),
    /// The full menu, under the 更多 button or the edge tab.
    OpenMenu,
}

/// Ctrl+Alt+Shift (⌃⌥⇧) + letter. These stay on the viewer.
pub const HOTKEYS: [(char, Action); 7] = [
    ('F', Action::Cmd(Cmd::Fullscreen)),
    ('G', Action::Cmd(Cmd::Game)),
    ('O', Action::OpenMenu),
    ('T', Action::Cmd(Cmd::Toolbar)),
    ('S', Action::Cmd(Cmd::Stats)),
    ('M', Action::Cmd(Cmd::Minimize)),
    ('Q', Action::Cmd(Cmd::Disconnect)),
];

pub fn hotkey(letter: char) -> Option<Action> {
    HOTKEYS.iter().find(|(k, _)| k.eq_ignore_ascii_case(&letter)).map(|(_, a)| *a)
}

fn hotkey_text(viewer: Viewer, k: char) -> String {
    match viewer {
        Viewer::Windows | Viewer::Linux => format!("Ctrl+Alt+Shift+{k}"),
        Viewer::Mac => format!("⌃⌥⇧{k}"),
    }
}

// ---- key combos ----

pub struct Combo {
    pub label: &'static str,
    /// As the host's system writes it (Windows-style names; Mac symbols for Mac hosts).
    pub keys: &'static str,
    /// PC Set-1 scancodes, pressed in order and released in reverse; Left Win is ⌘ on a Mac.
    pub scancodes: &'static [u16],
}

const WIN: u16 = 0xE05B;
const ALT: u16 = 0x38;
const CTRL: u16 = 0x1D;
const SHIFT: u16 = 0x2A;
const ESC: u16 = 0x01;
const TAB: u16 = 0x0F;
const SPACE: u16 = 0x39;

/// Combos a viewer can't type (the local system takes them) or that are hard to reach.
const MAC_COMBOS: &[Combo] = &[
    Combo { label: "强制退出应用", keys: "⌘⌥Esc", scancodes: &[WIN, ALT, ESC] },
    Combo { label: "Spotlight 搜索", keys: "⌘Space", scancodes: &[WIN, SPACE] },
    Combo { label: "切换应用", keys: "⌘Tab", scancodes: &[WIN, TAB] },
    Combo { label: "调度中心", keys: "⌃↑", scancodes: &[CTRL, 0xE048] },
    Combo { label: "截屏 / 录屏", keys: "⌘⇧5", scancodes: &[WIN, SHIFT, 0x06] },
    Combo { label: "切换输入法", keys: "⌃Space", scancodes: &[CTRL, SPACE] },
    Combo { label: "关闭窗口", keys: "⌘W", scancodes: &[WIN, 0x11] },
    Combo { label: "退出应用", keys: "⌘Q", scancodes: &[WIN, 0x10] },
    Combo { label: "锁定屏幕", keys: "⌃⌘Q", scancodes: &[CTRL, WIN, 0x10] },
];

/// No Ctrl+Alt+Del or Win+L: the secure desktop takes those, a host can't inject them.
const WINDOWS_COMBOS: &[Combo] = &[
    Combo { label: "开始菜单", keys: "Win", scancodes: &[WIN] },
    Combo { label: "切换窗口", keys: "Alt+Tab", scancodes: &[ALT, TAB] },
    Combo { label: "任务视图", keys: "Win+Tab", scancodes: &[WIN, TAB] },
    Combo { label: "显示桌面", keys: "Win+D", scancodes: &[WIN, 0x20] },
    Combo { label: "任务管理器", keys: "Ctrl+Shift+Esc", scancodes: &[CTRL, SHIFT, ESC] },
    Combo { label: "文件资源管理器", keys: "Win+E", scancodes: &[WIN, 0x12] },
    Combo { label: "运行", keys: "Win+R", scancodes: &[WIN, 0x13] },
    Combo { label: "截图", keys: "Win+Shift+S", scancodes: &[WIN, SHIFT, 0x1F] },
    Combo { label: "关闭窗口", keys: "Alt+F4", scancodes: &[ALT, 0x3E] },
    Combo { label: "切换输入法", keys: "Win+Space", scancodes: &[WIN, SPACE] },
];

const LINUX_COMBOS: &[Combo] = &[
    Combo { label: "活动概览 / 应用菜单", keys: "Super", scancodes: &[WIN] },
    Combo { label: "切换窗口", keys: "Alt+Tab", scancodes: &[ALT, TAB] },
    Combo { label: "打开终端", keys: "Ctrl+Alt+T", scancodes: &[CTRL, ALT, 0x14] },
    Combo { label: "显示桌面", keys: "Super+D", scancodes: &[WIN, 0x20] },
    Combo { label: "关闭窗口", keys: "Alt+F4", scancodes: &[ALT, 0x3E] },
    Combo { label: "锁定屏幕", keys: "Ctrl+Alt+L", scancodes: &[CTRL, ALT, 0x26] },
    Combo { label: "运行命令", keys: "Alt+F2", scancodes: &[ALT, 0x3C] },
    Combo { label: "切换输入法", keys: "Super+Space", scancodes: &[WIN, SPACE] },
];

pub fn combos(host_os: u8) -> &'static [Combo] {
    match host_os {
        OS_WINDOWS => WINDOWS_COMBOS,
        OS_LINUX => LINUX_COMBOS,
        _ => MAC_COMBOS,
    }
}

/// How a Mac host's combo reads on a Windows viewer ("Cmd+Option+Esc").
fn mac_keys_for_windows(k: &str) -> String {
    let mut out = Vec::new();
    let mut rest = String::new();
    for ch in k.chars() {
        match ch {
            '⌘' => out.push("Cmd".to_string()),
            '⌥' => out.push("Option".to_string()),
            '⌃' => out.push("Ctrl".to_string()),
            '⇧' => out.push("Shift".to_string()),
            c => rest.push(c),
        }
    }
    out.push(rest);
    out.join("+")
}

// ---- state the menus are built from ----

/// What the viewer knows about the running stream.
#[derive(Clone, Debug, Default)]
pub struct Stream {
    pub host_name: String,
    pub host_os: u8,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub kbps: u32,
    pub hevc: bool,
    pub display_id: u32,
    pub displays: Vec<DisplayInfo>,
    /// Hardware decoder (Windows only).
    pub decoder: Option<String>,
}

impl Stream {
    pub fn from_info(i: &SessionInfo, decoder: Option<String>) -> Stream {
        Stream {
            host_name: i.host_name.clone(),
            host_os: i.host_os,
            width: i.width,
            height: i.height,
            fps: i.fps,
            kbps: i.bitrate_kbps,
            hevc: i.hevc,
            display_id: i.display_id,
            displays: i.displays.clone(),
            decoder,
        }
    }
}

pub struct State<'a> {
    pub viewer: Viewer,
    pub settings: &'a Settings,
    pub stream: Option<&'a Stream>,
    /// The window size picked the stream size (Windows: dragged), so no resolution is checked.
    pub resolution_overridden: bool,
    pub hevc_available: bool,
    pub fullscreen: bool,
    pub game: bool,
}

impl State<'_> {
    /// Ctrl⇄Command only means something between a Mac and a non-Mac (Windows/Linux) machine.
    fn swap_applies(&self) -> bool {
        self.stream.is_some_and(|s| (s.host_os == OS_MAC) != (self.viewer.os() == OS_MAC))
    }

    fn swap_label(&self) -> &'static str {
        match self.viewer {
            Viewer::Windows | Viewer::Linux => "Ctrl 与 Command 互换",
            Viewer::Mac => "⌘ 与 Control 互换",
        }
    }

    fn host_os(&self) -> u8 {
        self.stream.map_or(OS_MAC, |s| s.host_os)
    }
}

// ---- menus ----

#[derive(Clone, Debug, PartialEq)]
pub enum Entry {
    Item {
        label: String,
        /// None: an information line (shown greyed).
        cmd: Option<Cmd>,
        checked: bool,
        enabled: bool,
        /// Right-hand text: a hotkey or a combo's keys.
        keys: Option<String>,
    },
    Sub {
        label: String,
        items: Vec<Entry>,
    },
    Separator,
}

impl Entry {
    fn cmd(label: impl Into<String>, cmd: Cmd, checked: bool) -> Entry {
        Entry::Item { label: label.into(), cmd: Some(cmd), checked, enabled: true, keys: None }
    }

    fn info(label: impl Into<String>) -> Entry {
        Entry::Item { label: label.into(), cmd: None, checked: false, enabled: false, keys: None }
    }

    fn with_hotkey(self, viewer: Viewer) -> Entry {
        match self {
            Entry::Item { label, cmd: Some(c), checked, enabled, .. } => Entry::Item {
                label,
                cmd: Some(c),
                checked,
                enabled,
                keys: c.hotkey().map(|k| hotkey_text(viewer, k)),
            },
            e => e,
        }
    }

    fn disabled(self) -> Entry {
        match self {
            Entry::Item { label, cmd, checked, keys, .. } => Entry::Item { label, cmd, checked, enabled: false, keys },
            e => e,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuKind {
    /// 更多 / edge tab / hotkey O.
    Full,
    /// 画质 button.
    Quality,
    /// 按键 button.
    Keys,
}

fn stream_items(st: &State, out: &mut Vec<Entry>) {
    let s = st.settings;
    if let Some(i) = st.stream {
        if i.displays.len() > 1 {
            let items = i
                .displays
                .iter()
                .enumerate()
                .map(|(k, d)| {
                    let label = format!("{}  {}×{}{}", d.name, d.width, d.height, if d.main { "（主）" } else { "" });
                    Entry::cmd(label, Cmd::Display(k), d.id == i.display_id)
                })
                .collect();
            out.push(Entry::Sub { label: "显示器".into(), items });
        }
    }
    let items = Resolution::ALL
        .iter()
        .map(|r| Entry::cmd(r.label(), Cmd::Resolution(*r), !st.resolution_overridden && s.resolution == *r))
        .collect();
    out.push(Entry::Sub { label: "分辨率".into(), items });
    let items = FPS_CHOICES.iter().map(|f| Entry::cmd(format!("{f} fps"), Cmd::Fps(*f), s.fps == *f)).collect();
    out.push(Entry::Sub { label: "帧率".into(), items });
    let items = Quality::ALL
        .iter()
        .map(|q| {
            let label = if *q == Quality::Custom {
                format!("自定义（{} Mbit/s，在主窗口设置里修改）", s.custom_mbps)
            } else {
                q.label().to_string()
            };
            Entry::cmd(label, Cmd::Quality(*q), s.quality == *q)
        })
        .collect();
    out.push(Entry::Sub { label: "画质".into(), items });
    let items = CodecPref::ALL
        .iter()
        .map(|c| {
            let e = Entry::cmd(c.label(), Cmd::Codec(*c), s.codec == *c);
            if *c == CodecPref::Hevc && !st.hevc_available {
                let note = match st.viewer {
                    Viewer::Windows => "（显卡不支持 HEVC 解码）",
                    Viewer::Mac => "（这台 Mac 不能硬件解码）",
                    Viewer::Linux => "（未找到 HEVC 解码器）",
                };
                Entry::cmd(format!("{}{note}", c.label()), Cmd::Codec(*c), s.codec == *c).disabled()
            } else {
                e
            }
        })
        .collect();
    out.push(Entry::Sub { label: "编码".into(), items });
}

fn combo_items(st: &State, out: &mut Vec<Entry>) {
    let mac_host = st.host_os() == OS_MAC;
    for (k, c) in combos(st.host_os()).iter().enumerate() {
        let keys = if mac_host && st.viewer != Viewer::Mac { mac_keys_for_windows(c.keys) } else { c.keys.to_string() };
        out.push(Entry::Item { label: c.label.into(), cmd: Some(Cmd::Combo(k)), checked: false, enabled: true, keys: Some(keys) });
    }
}

pub fn menu(kind: MenuKind, st: &State) -> Vec<Entry> {
    let s = st.settings;
    let v = st.viewer;
    let mut out = Vec::new();
    match kind {
        MenuKind::Quality => {
            stream_items(st, &mut out);
            out.push(Entry::Separator);
            out.push(Entry::cmd("光标画进视频", Cmd::CursorInVideo, s.cursor_in_video));
            if v != Viewer::Mac {
                out.push(Entry::cmd("垂直同步", Cmd::Vsync, s.vsync));
            }
            out.push(Entry::cmd("刷新画面", Cmd::Refresh, false));
        }
        MenuKind::Keys => {
            combo_items(st, &mut out);
            if st.swap_applies() {
                out.push(Entry::Separator);
                out.push(Entry::cmd(st.swap_label(), Cmd::SwapCtrlCmd, s.swap_ctrl_cmd));
            }
        }
        MenuKind::Full => {
            if let Some(i) = st.stream {
                out.push(Entry::info(format!(
                    "{}   {}×{} @{}  {}  {:.0} Mbit/s",
                    i.host_name,
                    i.width,
                    i.height,
                    i.fps,
                    if i.hevc { "HEVC" } else { "H.264" },
                    i.kbps as f64 / 1000.0
                )));
                if let Some(d) = &i.decoder {
                    out.push(Entry::info(format!("解码：{d}")));
                }
                out.push(Entry::Separator);
            }
            stream_items(st, &mut out);
            out.push(Entry::Separator);
            out.push(Entry::cmd("全屏", Cmd::Fullscreen, st.fullscreen).with_hotkey(v));
            out.push(Entry::cmd("游戏模式（锁定鼠标）", Cmd::Game, st.game).with_hotkey(v));
            out.push(Entry::cmd("声音", Cmd::Audio, s.audio));
            out.push(Entry::cmd("剪贴板同步", Cmd::Clipboard, s.clipboard));
            out.push(Entry::cmd("光标画进视频", Cmd::CursorInVideo, s.cursor_in_video));
            if st.swap_applies() {
                out.push(Entry::cmd(st.swap_label(), Cmd::SwapCtrlCmd, s.swap_ctrl_cmd));
            }
            if v != Viewer::Mac {
                out.push(Entry::cmd("垂直同步", Cmd::Vsync, s.vsync));
            }
            out.push(Entry::cmd("显示统计", Cmd::Stats, s.show_stats).with_hotkey(v));
            out.push(Entry::cmd("全屏时显示贴边工具条", Cmd::Toolbar, s.show_toolbar).with_hotkey(v));
            out.push(Entry::Separator);
            let mut combos = Vec::new();
            combo_items(st, &mut combos);
            out.push(Entry::Sub { label: "发送组合键".into(), items: combos });
            out.push(Entry::cmd("刷新画面", Cmd::Refresh, false));
            out.push(Entry::Separator);
            out.push(Entry::cmd("最小化", Cmd::Minimize, false).with_hotkey(v));
            out.push(Entry::cmd("断开连接", Cmd::Disconnect, false).with_hotkey(v));
        }
    }
    out
}

// ---- toolbar ----

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    /// Opens the 画质 menu.
    Quality,
    /// Opens the 按键 menu.
    Keys,
    Game,
    Audio,
    Stats,
    Fullscreen,
    /// Fullscreen panel only.
    Minimize,
    /// Fullscreen panel only.
    Disconnect,
    /// Opens the full menu.
    More,
}

impl Tool {
    /// The command a click runs; None for the menu buttons.
    pub fn cmd(self) -> Option<Cmd> {
        match self {
            Tool::Game => Some(Cmd::Game),
            Tool::Audio => Some(Cmd::Audio),
            Tool::Stats => Some(Cmd::Stats),
            Tool::Fullscreen => Some(Cmd::Fullscreen),
            Tool::Minimize => Some(Cmd::Minimize),
            Tool::Disconnect => Some(Cmd::Disconnect),
            Tool::Quality | Tool::Keys | Tool::More => None,
        }
    }

    pub fn menu(self) -> Option<MenuKind> {
        match self {
            Tool::Quality => Some(MenuKind::Quality),
            Tool::Keys => Some(MenuKind::Keys),
            Tool::More => Some(MenuKind::Full),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Tool::Quality => "quality",
            Tool::Keys => "keys",
            Tool::Game => "game",
            Tool::Audio => "audio",
            Tool::Stats => "stats",
            Tool::Fullscreen => "fullscreen",
            Tool::Minimize => "minimize",
            Tool::Disconnect => "disconnect",
            Tool::More => "more",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ToolItem {
    pub tool: Tool,
    pub label: &'static str,
    /// Toggles: on.
    pub active: bool,
}

/// Title-bar toolbar (`panel` false) or the fullscreen edge panel (true), left to right.
pub fn toolbar(st: &State, panel: bool) -> Vec<ToolItem> {
    let s = st.settings;
    let t = |tool, label, active| ToolItem { tool, label, active };
    let mut v = vec![
        t(Tool::Quality, "画质", false),
        t(Tool::Keys, "按键", false),
        t(Tool::Game, "游戏", st.game),
        t(Tool::Audio, "声音", s.audio),
        t(Tool::Stats, "统计", s.show_stats),
        t(Tool::Fullscreen, if st.fullscreen { "退出全屏" } else { "全屏" }, st.fullscreen),
    ];
    if panel {
        v.push(t(Tool::Minimize, "最小化", false));
        v.push(t(Tool::Disconnect, "断开", false));
    }
    v.push(t(Tool::More, "更多", false));
    v
}

// ---- display tabs ----

/// Quick display switch: one tab per display of the host, in the title bar (right after the
/// host name, the status text follows them) and at the start of the fullscreen edge panel.
/// Only when the host has more than one display.
#[derive(Clone, Debug, PartialEq)]
pub struct DisplayTab {
    /// "显示屏 1 (DELL U2723QE)"; just "显示屏 1" when the host gave no name.
    pub label: String,
    /// "显示屏 1": when the title bar is too narrow for the names.
    pub short: String,
    /// Tooltip: "DELL U2723QE  2560×1440（主）".
    pub tip: String,
    pub cmd: Cmd,
    pub current: bool,
}

/// Longest display name shown in a tab (characters); the tooltip has all of it.
const TAB_NAME_MAX: usize = 16;

pub fn display_tabs(st: &State) -> Vec<DisplayTab> {
    let Some(i) = st.stream.filter(|i| i.displays.len() > 1) else { return Vec::new() };
    i.displays
        .iter()
        .enumerate()
        .map(|(k, d)| {
            let short = format!("显示屏 {}", k + 1);
            let name = d.name.trim();
            let label = if name.is_empty() {
                short.clone()
            } else if name.chars().count() > TAB_NAME_MAX {
                format!("{short} ({}…)", name.chars().take(TAB_NAME_MAX - 1).collect::<String>().trim_end())
            } else {
                format!("{short} ({name})")
            };
            let tip = format!("{}  {}×{}{}", if name.is_empty() { &short } else { name }, d.width, d.height, if d.main { "（主）" } else { "" });
            DisplayTab { label, short, tip, cmd: Cmd::Display(k), current: d.id == i.display_id }
        })
        .collect()
}

// ---- applying commands ----

/// The settings part of a command. Returns Some(reconnect) when the command is a setting,
/// None for the others (fullscreen, game, combos, refresh, minimize, disconnect, display).
pub fn apply(cmd: Cmd, s: &mut Settings, game: bool) -> Option<bool> {
    Some(match cmd {
        Cmd::Resolution(r) => {
            s.resolution = r;
            true
        }
        Cmd::Fps(f) => {
            s.fps = f;
            true
        }
        Cmd::Quality(q) => {
            s.quality = q;
            true
        }
        Cmd::Codec(c) => {
            s.codec = c;
            true
        }
        Cmd::Audio => {
            s.audio = !s.audio;
            true
        }
        Cmd::Clipboard => {
            s.clipboard = !s.clipboard;
            true
        }
        Cmd::CursorInVideo => {
            s.cursor_in_video = !s.cursor_in_video;
            !game // game mode already has the host draw it
        }
        Cmd::SwapCtrlCmd => {
            s.swap_ctrl_cmd = !s.swap_ctrl_cmd;
            false
        }
        Cmd::Vsync => {
            s.vsync = !s.vsync;
            false
        }
        Cmd::Stats => {
            s.show_stats = !s.show_stats;
            false
        }
        Cmd::Toolbar => {
            s.show_toolbar = !s.show_toolbar;
            false
        }
        _ => return None,
    })
}

// ---- JSON for the Mac viewer ----

pub fn entries_json(entries: &[Entry]) -> Value {
    Value::Array(
        entries
            .iter()
            .map(|e| match e {
                Entry::Item { label, cmd, checked, enabled, keys } => json!({
                    "label": label, "id": cmd.map(|c| c.id()), "checked": checked, "enabled": enabled,
                    "keys": keys, "hotkey": cmd.and_then(|c| c.hotkey()).map(|k| k.to_ascii_lowercase().to_string()),
                }),
                Entry::Sub { label, items } => json!({ "label": label, "items": entries_json(items) }),
                Entry::Separator => json!({ "separator": true }),
            })
            .collect(),
    )
}

/// Everything the Mac viewer draws: menus, toolbar, combos (with scancodes), local settings.
pub fn ui_json(st: &State) -> Value {
    let tools = |panel| {
        Value::Array(
            toolbar(st, panel)
                .iter()
                .map(|t| json!({ "tool": t.tool.name(), "label": t.label, "active": t.active, "id": t.tool.cmd().map(|c| c.id()) }))
                .collect(),
        )
    };
    let s = st.settings;
    json!({
        "menus": {
            "full": entries_json(&menu(MenuKind::Full, st)),
            "quality": entries_json(&menu(MenuKind::Quality, st)),
            "keys": entries_json(&menu(MenuKind::Keys, st)),
        },
        "toolbar": tools(false),
        "panel": tools(true),
        "displays": display_tabs(st)
            .iter()
            .map(|t| json!({ "label": t.label, "short": t.short, "tip": t.tip, "id": t.cmd.id(), "current": t.current }))
            .collect::<Vec<_>>(),
        "combos": combos(st.host_os()).iter().map(|c| c.scancodes.to_vec()).collect::<Vec<_>>(),
        "show_stats": s.show_stats,
        "show_toolbar": s.show_toolbar,
        "edge_pos": s.edge_pos,
        "swap_ctrl_cmd": s.swap_ctrl_cmd && st.swap_applies(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stream(host_os: u8, displays: usize) -> Stream {
        Stream {
            host_name: "pc".into(),
            host_os,
            width: 2560,
            height: 1440,
            fps: 120,
            kbps: 80_000,
            hevc: true,
            display_id: 2,
            displays: (1..=displays as u32)
                .map(|id| DisplayInfo { id, width: 2560, height: 1440, main: id == 1, name: format!("D{id}") })
                .collect(),
            decoder: None,
        }
    }

    fn state<'a>(viewer: Viewer, s: &'a Settings, st: Option<&'a Stream>) -> State<'a> {
        State { viewer, settings: s, stream: st, resolution_overridden: false, hevc_available: true, fullscreen: false, game: false }
    }

    fn ids(es: &[Entry], out: &mut Vec<u32>) {
        for e in es {
            match e {
                Entry::Item { cmd: Some(c), .. } => out.push(c.id()),
                Entry::Sub { items, .. } => ids(items, out),
                _ => {}
            }
        }
    }

    #[test]
    fn ids_round_trip() {
        let s = Settings::default();
        let st = stream(OS_WINDOWS, 3);
        let mut all = Vec::new();
        for k in [MenuKind::Full, MenuKind::Quality, MenuKind::Keys] {
            ids(&menu(k, &state(Viewer::Mac, &s, Some(&st))), &mut all);
            ids(&menu(k, &state(Viewer::Windows, &s, Some(&st))), &mut all);
            ids(&menu(k, &state(Viewer::Linux, &s, Some(&st))), &mut all);
        }
        assert!(all.len() > 40);
        for id in all {
            assert_eq!(Cmd::from_id(id).map(Cmd::id), Some(id), "id {id}");
        }
        assert_eq!(Cmd::from_id(999), None);
        assert_eq!(Cmd::from_id(1509), None);
    }

    #[test]
    fn combos_follow_the_host() {
        let s = Settings::default();
        let (mac, win) = (stream(OS_MAC, 1), stream(OS_WINDOWS, 1));
        let keys = |v, st| menu(MenuKind::Keys, &state(v, &s, Some(st)));
        let first = |es: Vec<Entry>| match &es[0] {
            Entry::Item { label, keys, .. } => (label.clone(), keys.clone().unwrap()),
            _ => panic!(),
        };
        assert_eq!(first(keys(Viewer::Windows, &mac)), ("强制退出应用".into(), "Cmd+Option+Esc".into()));
        assert_eq!(first(keys(Viewer::Mac, &mac)), ("强制退出应用".into(), "⌘⌥Esc".into()));
        assert_eq!(first(keys(Viewer::Mac, &win)), ("开始菜单".into(), "Win".into()));
        // Mac -> Mac and Linux -> Windows: nothing to swap.
        let linux = stream(OS_LINUX, 1);
        assert!(!keys(Viewer::Mac, &mac).iter().any(|e| matches!(e, Entry::Item { cmd: Some(Cmd::SwapCtrlCmd), .. })));
        assert!(!keys(Viewer::Linux, &win).iter().any(|e| matches!(e, Entry::Item { cmd: Some(Cmd::SwapCtrlCmd), .. })));
        assert!(keys(Viewer::Linux, &mac).iter().any(|e| matches!(e, Entry::Item { cmd: Some(Cmd::SwapCtrlCmd), .. })));
        assert!(keys(Viewer::Windows, &mac).iter().any(|e| matches!(e, Entry::Item { cmd: Some(Cmd::SwapCtrlCmd), .. })));
        assert_eq!(first(keys(Viewer::Windows, &linux)), ("活动概览 / 应用菜单".into(), "Super".into()));
    }

    #[test]
    fn full_menu_shape() {
        let s = Settings::default();
        let st = stream(OS_WINDOWS, 1);
        let m = menu(MenuKind::Full, &state(Viewer::Mac, &s, Some(&st)));
        let labels: Vec<_> = m
            .iter()
            .filter_map(|e| match e {
                Entry::Item { label, .. } | Entry::Sub { label, .. } => Some(label.as_str()),
                _ => None,
            })
            .collect();
        // One display: no 显示器 submenu; no 垂直同步 on the Mac.
        assert!(!labels.contains(&"显示器"));
        assert!(!labels.contains(&"垂直同步"));
        assert!(labels.contains(&"⌘ 与 Control 互换"));
        let fs = m.iter().find(|e| matches!(e, Entry::Item { cmd: Some(Cmd::Fullscreen), .. })).unwrap();
        assert!(matches!(fs, Entry::Item { keys: Some(k), .. } if k == "⌃⌥⇧F"));
        let w = menu(MenuKind::Full, &state(Viewer::Windows, &s, Some(&stream(OS_MAC, 2))));
        assert!(matches!(&w[2], Entry::Sub { label, items } if label == "显示器" && items.len() == 2));
        assert!(w.iter().any(|e| matches!(e, Entry::Item { keys: Some(k), cmd: Some(Cmd::Disconnect), .. } if k == "Ctrl+Alt+Shift+Q")));
    }

    #[test]
    fn apply_says_when_to_reconnect() {
        let mut s = Settings::default();
        assert_eq!(apply(Cmd::Fps(60), &mut s, false), Some(true));
        assert_eq!(s.fps, 60);
        assert_eq!(apply(Cmd::Stats, &mut s, false), Some(false));
        assert_eq!(apply(Cmd::CursorInVideo, &mut s, true), Some(false));
        assert_eq!(apply(Cmd::CursorInVideo, &mut s, false), Some(true));
        assert_eq!(apply(Cmd::Fullscreen, &mut s, false), None);
        assert_eq!(hotkey('o'), Some(Action::OpenMenu));
        assert_eq!(Cmd::Game.hotkey(), Some('G'));
    }

    #[test]
    fn toolbar_matches_spec() {
        let s = Settings::default();
        let mut st = state(Viewer::Mac, &s, None);
        let names: Vec<_> = toolbar(&st, false).iter().map(|t| t.label).collect();
        assert_eq!(names, ["画质", "按键", "游戏", "声音", "统计", "全屏", "更多"]);
        st.fullscreen = true;
        let names: Vec<_> = toolbar(&st, true).iter().map(|t| t.label).collect();
        assert_eq!(names, ["画质", "按键", "游戏", "声音", "统计", "退出全屏", "最小化", "断开", "更多"]);
        let j = ui_json(&st);
        assert_eq!(j["panel"].as_array().unwrap().len(), 9);
        assert_eq!(j["combos"].as_array().unwrap().len(), MAC_COMBOS.len());
        assert!(j["displays"].as_array().unwrap().is_empty());
    }

    #[test]
    fn display_tabs_only_with_several_displays() {
        let s = Settings::default();
        let one = stream(OS_WINDOWS, 1);
        assert!(display_tabs(&state(Viewer::Mac, &s, Some(&one))).is_empty());
        let mut two = stream(OS_WINDOWS, 2);
        two.displays[0].name = "DELL U2723QE".into();
        two.displays[1].name = "  ".into();
        let tabs = display_tabs(&state(Viewer::Mac, &s, Some(&two)));
        assert_eq!(tabs.len(), 2);
        assert_eq!(tabs[0].label, "显示屏 1 (DELL U2723QE)");
        assert_eq!(tabs[0].tip, "DELL U2723QE  2560×1440（主）");
        assert_eq!(tabs[1].label, "显示屏 2");
        assert_eq!((tabs[0].current, tabs[1].current), (false, true));
        assert_eq!(tabs[1].cmd, Cmd::Display(1));
        two.displays[0].name = "Built-in Retina Display".into();
        let tabs = display_tabs(&state(Viewer::Mac, &s, Some(&two)));
        assert_eq!(tabs[0].label, "显示屏 1 (Built-in Retina…)");
        let j = ui_json(&state(Viewer::Mac, &s, Some(&two)));
        assert_eq!(j["displays"][1]["id"], Cmd::Display(1).id());
        assert_eq!(j["displays"][1]["current"], true);
    }
}
