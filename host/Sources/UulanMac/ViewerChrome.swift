import AppKit
import QuartzCore

// Native AppKit in-session chrome for the Mac viewer (UI_SPEC.md):
// - ViewerUIModel: parsed JSON from crates/core/src/session_ui.rs (`ui_json`).
// - ViewerMenuBuilder: builds native NSMenu for Full / Quality / Keys without double shortcuts.
// - ViewerToolbarController: compact titlebar NSToolbar (.unifiedCompact) for windowed mode.
// - EdgeChromeView: fullscreen top-edge draggable tab (56x12 / stats pill) + height-40 panel.
// - ToastView: centered click-through translucent status toast.

// MARK: - Model (parsed from session_ui::ui_json)

enum ViewerMenuEntry {
    case separator
    case sub(label: String, items: [ViewerMenuEntry])
    case item(label: String, id: UInt32?, checked: Bool, enabled: Bool, keys: String?, hotkey: String?)
}

struct ViewerToolDef {
    let tool: String
    let label: String
    let active: Bool
    let id: UInt32?
}

/// One display of the host (session_ui::display_tabs): only when it has more than one.
struct ViewerDisplayTab: Equatable {
    let label: String
    let short: String
    let tip: String
    let id: UInt32
    let current: Bool
}

struct ViewerUIModel {
    var menus: [String: [ViewerMenuEntry]] = [:]
    var toolbar: [ViewerToolDef] = []
    var panel: [ViewerToolDef] = []
    var displays: [ViewerDisplayTab] = []
    var combos: [[UInt16]] = []
    var showStats: Bool = false
    var showToolbar: Bool = true
    var edgePos: CGFloat = 0.5
    var swapCtrlCmd: Bool = false

    static func parse(json: String) -> ViewerUIModel? {
        guard let obj = (try? JSONSerialization.jsonObject(with: Data(json.utf8))) as? [String: Any] else {
            return nil
        }
        var m = ViewerUIModel()
        if let menusObj = obj["menus"] as? [String: Any] {
            for (k, v) in menusObj {
                if let arr = v as? [[String: Any]] {
                    m.menus[k] = parseEntries(arr)
                }
            }
        }
        if let arr = obj["toolbar"] as? [[String: Any]] {
            m.toolbar = parseTools(arr)
        }
        if let arr = obj["panel"] as? [[String: Any]] {
            m.panel = parseTools(arr)
        }
        if let arr = obj["displays"] as? [[String: Any]] {
            m.displays = arr.compactMap { d in
                guard let label = d["label"] as? String, let id = (d["id"] as? NSNumber)?.uint32Value else { return nil }
                return ViewerDisplayTab(
                    label: label,
                    short: (d["short"] as? String) ?? label,
                    tip: (d["tip"] as? String) ?? label,
                    id: id,
                    current: (d["current"] as? Bool) ?? false)
            }
        }
        if let arr = obj["combos"] as? [[Any]] {
            m.combos = arr.map { row in
                row.compactMap { ($0 as? NSNumber)?.uint16Value }
            }
        }
        if let b = obj["show_stats"] as? Bool { m.showStats = b }
        if let b = obj["show_toolbar"] as? Bool { m.showToolbar = b }
        if let n = obj["edge_pos"] as? NSNumber {
            m.edgePos = CGFloat(max(0.0, min(1.0, n.doubleValue)))
        }
        if let b = obj["swap_ctrl_cmd"] as? Bool { m.swapCtrlCmd = b }
        return m
    }

    private static func parseEntries(_ arr: [[String: Any]]) -> [ViewerMenuEntry] {
        var out: [ViewerMenuEntry] = []
        out.reserveCapacity(arr.count)
        for d in arr {
            if (d["separator"] as? Bool) == true {
                out.append(.separator)
                continue
            }
            guard let label = d["label"] as? String else { continue }
            if let sub = d["items"] as? [[String: Any]] {
                out.append(.sub(label: label, items: parseEntries(sub)))
                continue
            }
            let id = (d["id"] as? NSNumber)?.uint32Value
            let checked = (d["checked"] as? Bool) ?? false
            let enabled = (d["enabled"] as? Bool) ?? false
            let keys = d["keys"] as? String
            let hotkey = d["hotkey"] as? String
            out.append(.item(label: label, id: id, checked: checked, enabled: enabled, keys: keys, hotkey: hotkey))
        }
        return out
    }

    private static func parseTools(_ arr: [[String: Any]]) -> [ViewerToolDef] {
        arr.compactMap { d in
            guard let tool = d["tool"] as? String, let label = d["label"] as? String else { return nil }
            let active = (d["active"] as? Bool) ?? false
            let id = (d["id"] as? NSNumber)?.uint32Value
            return ViewerToolDef(tool: tool, label: label, active: active, id: id)
        }
    }
}

// MARK: - Shared Styling & Icons

enum ViewerChromeStyle {
    static func symbolName(for tool: String, active: Bool) -> String {
        switch tool {
        case "quality": return "slider.horizontal.3"
        case "keys": return "keyboard"
        case "game": return active ? "gamecontroller.fill" : "gamecontroller"
        case "audio": return active ? "speaker.wave.2" : "speaker.slash"
        case "stats": return active ? "chart.bar.fill" : "chart.bar"
        case "fullscreen": return active ? "arrow.down.right.and.arrow.up.left" : "arrow.up.left.and.arrow.down.right"
        case "minimize": return "minus"
        case "disconnect": return "power"
        case "more": return "ellipsis.circle"
        default: return "circle"
        }
    }

    static func symbolImage(_ name: String, pointSize: CGFloat = 12, weight: NSFont.Weight = .medium) -> NSImage? {
        let cfg = NSImage.SymbolConfiguration(pointSize: pointSize, weight: weight)
        let img = NSImage(systemSymbolName: name, accessibilityDescription: nil)?.withSymbolConfiguration(cfg)
        img?.isTemplate = true
        return img
    }

    static func menuKind(for tool: String) -> String? {
        switch tool {
        case "quality": return "quality"
        case "keys": return "keys"
        case "more": return "full"
        default: return nil
        }
    }

    static func isHighlightToggle(_ tool: String) -> Bool {
        tool == "game" || tool == "stats"
    }
}

// MARK: - Native NSMenu Builder

enum ViewerMenuBuilder {
    static func build(entries: [ViewerMenuEntry], target: AnyObject, action: Selector, delegate: NSMenuDelegate?) -> NSMenu {
        let menu = NSMenu()
        menu.autoenablesItems = false
        menu.delegate = delegate
        populate(menu, entries: entries, target: target, action: action)
        return menu
    }

    private static func populate(_ menu: NSMenu, entries: [ViewerMenuEntry], target: AnyObject, action: Selector) {
        for entry in entries {
            switch entry {
            case .separator:
                menu.addItem(.separator())
            case let .sub(label, items):
                let item = NSMenuItem(title: label, action: nil, keyEquivalent: "")
                let sub = NSMenu(title: label)
                sub.autoenablesItems = false
                populate(sub, entries: items, target: target, action: action)
                item.submenu = sub
                menu.addItem(item)
            case let .item(label, id, checked, enabled, keys, hotkey):
                guard let id else {
                    // Greyed read-only info row.
                    let info = NSMenuItem(title: label, action: nil, keyEquivalent: "")
                    info.isEnabled = false
                    menu.addItem(info)
                    continue
                }
                let item = NSMenuItem(title: label, action: action, keyEquivalent: "")
                item.target = target
                item.tag = Int(id)
                item.state = checked ? .on : .off
                item.isEnabled = enabled
                if let hk = hotkey, !hk.isEmpty {
                    // Local viewer shortcut: let AppKit draw ⌃⌥⇧X via keyEquivalent without duplicating `keys`.
                    item.keyEquivalent = hk
                    item.keyEquivalentModifierMask = [.control, .option, .shift]
                } else if let k = keys, !k.isEmpty {
                    // Remote key combo: show right-aligned hint text without binding a local keyEquivalent.
                    let para = NSMutableParagraphStyle()
                    para.tabStops = [NSTextTab(textAlignment: .right, location: 220)]
                    let attr = NSMutableAttributedString(
                        string: "\(label)\t",
                        attributes: [
                            .font: NSFont.menuFont(ofSize: 0),
                            .paragraphStyle: para,
                        ]
                    )
                    attr.append(NSAttributedString(
                        string: k,
                        attributes: [
                            .font: NSFont.menuFont(ofSize: 12),
                            .foregroundColor: NSColor.secondaryLabelColor,
                            .paragraphStyle: para,
                        ]
                    ))
                    item.attributedTitle = attr
                }
                menu.addItem(item)
            }
        }
    }
}

// MARK: - Non-focus-stealing Pill Button

/// Compact button used in both the titlebar NSToolbar and the fullscreen dark edge panel.
final class ChromePillButton: NSButton {
    let toolName: String
    var cmdId: UInt32?
    var menuKind: String?
    var isActiveHighlight = false { didSet { updateAppearance() } }
    private let darkSurface: Bool
    private let dangerHover: Bool
    private var hovered = false { didSet { updateAppearance() } }
    private var trackingAreaRef: NSTrackingArea?

    init(toolName: String, label: String, darkSurface: Bool) {
        self.toolName = toolName
        self.darkSurface = darkSurface
        self.dangerHover = (toolName == "disconnect")
        super.init(frame: .zero)
        isBordered = false
        setButtonType(.momentaryChange)
        imagePosition = .imageLeading
        imageHugsTitle = true
        font = NSFont.systemFont(ofSize: 12, weight: .regular)
        refusesFirstResponder = true
        wantsLayer = true
        layer?.cornerRadius = 5
        title = label
        updateAppearance()
    }

    required init?(coder: NSCoder) { fatalError() }

    override var acceptsFirstResponder: Bool { false }

    override var intrinsicContentSize: NSSize {
        let base = super.intrinsicContentSize
        let padX: CGFloat = title.isEmpty ? 12 : 14
        return NSSize(width: ceil(base.width) + padX, height: darkSurface ? 28 : 24)
    }

    override func updateTrackingAreas() {
        if let t = trackingAreaRef { removeTrackingArea(t) }
        let t = NSTrackingArea(rect: .zero, options: [.mouseEnteredAndExited, .activeInKeyWindow, .inVisibleRect], owner: self, userInfo: nil)
        addTrackingArea(t)
        trackingAreaRef = t
        super.updateTrackingAreas()
    }

    override func mouseEntered(with event: NSEvent) { hovered = true }
    override func mouseExited(with event: NSEvent) { hovered = false }

    func configure(def: ViewerToolDef) {
        cmdId = def.id
        menuKind = ViewerChromeStyle.menuKind(for: def.tool)
        title = def.label
        image = ViewerChromeStyle.symbolImage(ViewerChromeStyle.symbolName(for: def.tool, active: def.active), pointSize: 12)
        isActiveHighlight = ViewerChromeStyle.isHighlightToggle(def.tool) && def.active
        toolTip = def.label
        invalidateIntrinsicContentSize()
        updateAppearance()
    }

    func updateAppearance() {
        let fg: NSColor
        let bg: NSColor
        if darkSurface {
            if dangerHover && hovered {
                fg = .white
                bg = NSColor(red: 0.77, green: 0.17, blue: 0.11, alpha: 0.95)
            } else if isActiveHighlight {
                fg = NSColor(red: 0.38, green: 0.80, blue: 1.0, alpha: 1.0)
                bg = NSColor(red: 0.15, green: 0.25, blue: 0.36, alpha: 0.95)
            } else if hovered {
                fg = NSColor(white: 0.96, alpha: 1.0)
                bg = NSColor(white: 1.0, alpha: 0.14)
            } else {
                fg = NSColor(white: 0.90, alpha: 1.0)
                bg = .clear
            }
        } else {
            if isActiveHighlight {
                fg = .controlAccentColor
                bg = NSColor.controlAccentColor.withAlphaComponent(0.16)
            } else if hovered {
                fg = .labelColor
                bg = NSColor.labelColor.withAlphaComponent(0.08)
            } else {
                fg = .labelColor
                bg = .clear
            }
        }
        contentTintColor = fg
        attributedTitle = NSAttributedString(
            string: title,
            attributes: [
                .font: font ?? NSFont.systemFont(ofSize: 12),
                .foregroundColor: fg,
            ]
        )
        layer?.backgroundColor = bg.cgColor
    }
}

// MARK: - Display Tabs (quick display switch)

/// One display tab: the current one is raised, the others are plain text until hovered.
final class DisplayTabButton: NSButton {
    let cmdId: UInt32
    var isCurrent = false { didSet { updateAppearance() } }
    private let darkSurface: Bool
    private var hovered = false { didSet { updateAppearance() } }
    private var trackingAreaRef: NSTrackingArea?

    init(tab: ViewerDisplayTab, label: String, darkSurface: Bool) {
        self.cmdId = tab.id
        self.darkSurface = darkSurface
        super.init(frame: .zero)
        isBordered = false
        setButtonType(.momentaryChange)
        refusesFirstResponder = true
        font = NSFont.systemFont(ofSize: 12, weight: .regular)
        wantsLayer = true
        layer?.cornerRadius = 6
        title = label
        toolTip = tab.tip
        isCurrent = tab.current
        updateAppearance()
    }

    required init?(coder: NSCoder) { fatalError() }

    override var acceptsFirstResponder: Bool { false }

    override var intrinsicContentSize: NSSize {
        let base = super.intrinsicContentSize
        return NSSize(width: ceil(base.width) + 18, height: darkSurface ? 26 : 22)
    }

    override func updateTrackingAreas() {
        if let t = trackingAreaRef { removeTrackingArea(t) }
        let t = NSTrackingArea(rect: .zero, options: [.mouseEnteredAndExited, .activeInKeyWindow, .inVisibleRect], owner: self, userInfo: nil)
        addTrackingArea(t)
        trackingAreaRef = t
        super.updateTrackingAreas()
    }

    override func mouseEntered(with event: NSEvent) { hovered = true }
    override func mouseExited(with event: NSEvent) { hovered = false }

    override func viewDidChangeEffectiveAppearance() {
        super.viewDidChangeEffectiveAppearance()
        updateAppearance()
    }

    func updateAppearance() {
        let dark = darkSurface || effectiveAppearance.bestMatch(from: [.aqua, .darkAqua]) == .darkAqua
        let lit = isCurrent || hovered
        let fg: NSColor = darkSurface ? NSColor(white: lit ? 0.97 : 0.72, alpha: 1) : (lit ? .labelColor : .secondaryLabelColor)
        var bg = NSColor.clear
        var border = NSColor.clear
        if isCurrent {
            bg = dark ? NSColor(white: 1, alpha: darkSurface ? 0.16 : 0.13) : .white
            border = darkSurface ? .clear : (dark ? NSColor(white: 1, alpha: 0.10) : NSColor(white: 0, alpha: 0.13))
        } else if hovered {
            bg = dark ? NSColor(white: 1, alpha: 0.08) : NSColor(white: 0, alpha: 0.06)
        }
        attributedTitle = NSAttributedString(
            string: title,
            attributes: [.font: NSFont.systemFont(ofSize: 12, weight: isCurrent ? .medium : .regular), .foregroundColor: fg])
        layer?.backgroundColor = bg.cgColor
        layer?.borderColor = border.cgColor
        layer?.borderWidth = border == .clear ? 0 : 0.5
    }
}

/// The row of display tabs; empty (and hidden) when the host has one display.
final class DisplayTabsView: NSStackView {
    var onSelect: ((UInt32) -> Void)?
    private let darkSurface: Bool
    private var shown: [ViewerDisplayTab] = []
    private var useShort = false

    init(darkSurface: Bool) {
        self.darkSurface = darkSurface
        super.init(frame: .zero)
        orientation = .horizontal
        alignment = .centerY
        spacing = 3
        setHuggingPriority(.defaultHigh, for: .horizontal)
        isHidden = true
    }

    required init?(coder: NSCoder) { fatalError() }

    func update(_ tabs: [ViewerDisplayTab], short: Bool) {
        guard tabs != shown || short != useShort else { return }
        shown = tabs
        useShort = short
        for v in arrangedSubviews {
            removeArrangedSubview(v)
            v.removeFromSuperview()
        }
        for t in tabs {
            let b = DisplayTabButton(tab: t, label: short ? t.short : t.label, darkSurface: darkSurface)
            b.target = self
            b.action = #selector(clicked(_:))
            addArrangedSubview(b)
        }
        isHidden = tabs.isEmpty
        invalidateIntrinsicContentSize()
    }

    @objc private func clicked(_ sender: DisplayTabButton) {
        if !sender.isCurrent { onSelect?(sender.cmdId) }
    }
}

// MARK: - Windowed Titlebar NSToolbar (.unifiedCompact)

final class ViewerToolbarController: NSObject, NSToolbarDelegate {
    private static let toolbarId = NSToolbar.Identifier("uulan.viewer.toolbar")
    private static let statsItemId = NSToolbarItem.Identifier("uulan.viewer.stats")
    private static let displaysItemId = NSToolbarItem.Identifier("uulan.viewer.displays")
    private static let defaultTools = ["quality", "keys", "game", "audio", "stats", "fullscreen", "more"]

    let toolbar: NSToolbar
    private let statsField: NSTextField
    private var buttons: [String: ChromePillButton] = [:]
    private var toolOrder: [String] = ViewerToolbarController.defaultTools
    /// Display tabs, after the title and before the status text.
    private let displayTabs = DisplayTabsView(darkSurface: false)
    private var hasDisplays = false

    var onCommand: ((UInt32) -> Void)?
    var onMenu: ((String, NSView) -> Void)?

    override init() {
        toolbar = NSToolbar(identifier: Self.toolbarId)
        statsField = NSTextField(labelWithString: "")
        super.init()
        statsField.font = NSFont.monospacedDigitSystemFont(ofSize: 11.5, weight: .regular)
        statsField.textColor = .secondaryLabelColor
        statsField.lineBreakMode = .byTruncatingTail
        statsField.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        statsField.setContentHuggingPriority(.defaultLow, for: .horizontal)

        displayTabs.onSelect = { [weak self] id in self?.onCommand?(id) }

        toolbar.delegate = self
        toolbar.displayMode = .iconOnly
        toolbar.allowsUserCustomization = false
        toolbar.autosavesConfiguration = false
        toolbar.showsBaselineSeparator = false

        // Pre-populate default toolbar buttons so the titlebar looks populated immediately.
        let placeholders: [(String, String)] = [
            ("quality", "画质"), ("keys", "按键"), ("game", "游戏"),
            ("audio", "声音"), ("stats", "统计"), ("fullscreen", "全屏"), ("more", "更多"),
        ]
        for (name, label) in placeholders {
            let b = makeButton(name: name, label: label)
            b.configure(def: ViewerToolDef(tool: name, label: label, active: false, id: nil))
            buttons[name] = b
        }
    }

    private func makeButton(name: String, label: String) -> ChromePillButton {
        let b = ChromePillButton(toolName: name, label: label, darkSurface: false)
        b.target = self
        b.action = #selector(buttonClicked(_:))
        return b
    }

    @objc private func buttonClicked(_ sender: ChromePillButton) {
        if let kind = sender.menuKind {
            onMenu?(kind, sender)
        } else if let id = sender.cmdId {
            onCommand?(id)
        }
    }

    func update(model: ViewerUIModel) {
        displayTabs.update(model.displays, short: model.displays.count > 3)
        let withDisplays = !model.displays.isEmpty
        if withDisplays != hasDisplays {
            hasDisplays = withDisplays
            rebuildItems()
        }
        guard !model.toolbar.isEmpty else { return }
        let newOrder = model.toolbar.map { $0.tool }
        for def in model.toolbar {
            let btn = buttons[def.tool] ?? {
                let b = makeButton(name: def.tool, label: def.label)
                buttons[def.tool] = b
                return b
            }()
            btn.configure(def: def)
            btn.sizeToFit()
        }
        if newOrder != toolOrder {
            toolOrder = newOrder
            rebuildItems()
        }
    }

    func updateStats(_ text: String, showStats: Bool, gameMode: Bool) {
        var out = ""
        if gameMode { out += "游戏模式" }
        if showStats && !text.isEmpty {
            if !out.isEmpty { out += " · " }
            out += text
        }
        statsField.stringValue = out
        statsField.isHidden = out.isEmpty
    }

    func buttonView(for tool: String) -> NSView? {
        buttons[tool]
    }

    private func rebuildItems() {
        while !toolbar.items.isEmpty {
            toolbar.removeItem(at: 0)
        }
        for (idx, id) in toolbarDefaultItemIdentifiers(toolbar).enumerated() {
            toolbar.insertItem(withItemIdentifier: id, at: idx)
        }
    }

    private static func itemId(for tool: String) -> NSToolbarItem.Identifier {
        NSToolbarItem.Identifier("uulan.viewer.tool.\(tool)")
    }

    func toolbarAllowedItemIdentifiers(_ toolbar: NSToolbar) -> [NSToolbarItem.Identifier] {
        toolbarDefaultItemIdentifiers(toolbar)
    }

    func toolbarDefaultItemIdentifiers(_ toolbar: NSToolbar) -> [NSToolbarItem.Identifier] {
        var ids: [NSToolbarItem.Identifier] = hasDisplays ? [Self.displaysItemId] : []
        ids += [Self.statsItemId, .flexibleSpace]
        ids.append(contentsOf: toolOrder.map(Self.itemId(for:)))
        return ids
    }

    func toolbar(_ toolbar: NSToolbar, itemForItemIdentifier itemIdentifier: NSToolbarItem.Identifier, willBeInsertedIntoToolbar flag: Bool) -> NSToolbarItem? {
        if itemIdentifier == Self.displaysItemId {
            let item = NSToolbarItem(itemIdentifier: itemIdentifier)
            item.view = displayTabs
            item.isNavigational = true
            item.label = "显示屏"
            return item
        }
        if itemIdentifier == Self.statsItemId {
            let item = NSToolbarItem(itemIdentifier: itemIdentifier)
            item.view = statsField
            item.isNavigational = true
            return item
        }
        let prefix = "uulan.viewer.tool."
        guard itemIdentifier.rawValue.hasPrefix(prefix) else { return nil }
        let name = String(itemIdentifier.rawValue.dropFirst(prefix.count))
        guard let btn = buttons[name] else { return nil }
        let item = NSToolbarItem(itemIdentifier: itemIdentifier)
        item.view = btn
        item.label = btn.title
        item.toolTip = btn.title
        return item
    }
}

// MARK: - Fullscreen Top-Edge Tab & Collapsible Panel

/// In-window subview hosted inside ViewerView so clicking it never steals keyboard focus.
final class EdgeChromeView: NSView {
    private static let tabPillWidth: CGFloat = 56
    private static let tabPillHeight: CGFloat = 12
    private static let tabStatsHeight: CGFloat = 22
    private static let panelHeight: CGFloat = 40
    private static let collapseDelay: TimeInterval = 0.7

    private(set) var expanded = false
    private(set) var edgePos: CGFloat = 0.5
    private var showStats = false
    private var statsText = ""
    private var panelDefs: [ViewerToolDef] = []
    private var displays: [ViewerDisplayTab] = []
    private let panelDisplayTabs = DisplayTabsView(darkSurface: true)
    private var menuOpen = false

    private var collapseTimer: Timer?
    private var trackingAreaRef: NSTrackingArea?

    // Collapsed tab subviews.
    private let tabContainer = NSView()
    private let tabStatsLabel = NSTextField(labelWithString: "")
    private let tabChevron = NSImageView()
    private var dragStartScreenX: CGFloat = 0
    private var dragStartFrameX: CGFloat = 0
    private var didDrag = false

    // Expanded panel subviews.
    private let panelContainer = NSView()
    private let panelStack = NSStackView()
    private let panelStatsLabel = NSTextField(labelWithString: "")
    private var panelButtons: [ChromePillButton] = []
    private let collapseBtn: ChromePillButton

    var onCommand: ((UInt32) -> Void)?
    var onMenu: ((String, NSView) -> Void)?
    var onEdgePosChanged: ((CGFloat) -> Void)?

    override init(frame frameRect: NSRect) {
        collapseBtn = ChromePillButton(toolName: "collapse", label: "收起", darkSurface: true)
        super.init(frame: frameRect)
        wantsLayer = true
        layer?.masksToBounds = false

        setupTab()
        setupPanel()
        setExpanded(false, relayout: false)
    }

    required init?(coder: NSCoder) { fatalError() }

    override var acceptsFirstResponder: Bool { false }

    override func resetCursorRects() {
        addCursorRect(bounds, cursor: .arrow)
    }

    private func setupTab() {
        tabContainer.wantsLayer = true
        tabContainer.layer?.backgroundColor = NSColor(white: 0.12, alpha: 0.88).cgColor
        tabContainer.layer?.borderColor = NSColor(white: 1.0, alpha: 0.14).cgColor
        tabContainer.layer?.borderWidth = 0.5
        tabContainer.layer?.cornerRadius = 6
        tabContainer.layer?.maskedCorners = [.layerMinXMinYCorner, .layerMaxXMinYCorner]

        tabStatsLabel.font = NSFont.monospacedDigitSystemFont(ofSize: 11, weight: .medium)
        tabStatsLabel.textColor = NSColor(white: 0.92, alpha: 1.0)
        tabStatsLabel.lineBreakMode = .byTruncatingTail

        tabChevron.image = ViewerChromeStyle.symbolImage("chevron.down", pointSize: 9, weight: .semibold)
        tabChevron.contentTintColor = NSColor(white: 0.82, alpha: 1.0)
        tabChevron.imageScaling = .scaleProportionallyDown

        tabContainer.addSubview(tabStatsLabel)
        tabContainer.addSubview(tabChevron)
        addSubview(tabContainer)
    }

    private func setupPanel() {
        panelContainer.wantsLayer = true
        panelContainer.layer?.backgroundColor = NSColor(white: 0.11, alpha: 0.93).cgColor
        panelContainer.layer?.borderColor = NSColor(white: 1.0, alpha: 0.15).cgColor
        panelContainer.layer?.borderWidth = 0.5
        panelContainer.layer?.cornerRadius = 8
        panelContainer.layer?.maskedCorners = [.layerMinXMinYCorner, .layerMaxXMinYCorner]

        panelStatsLabel.font = NSFont.monospacedDigitSystemFont(ofSize: 11.5, weight: .regular)
        panelStatsLabel.textColor = NSColor(white: 0.78, alpha: 1.0)
        panelStatsLabel.lineBreakMode = .byTruncatingTail
        panelStatsLabel.setContentHuggingPriority(.defaultHigh, for: .horizontal)

        panelDisplayTabs.onSelect = { [weak self] id in
            self?.collapseNow()
            self?.onCommand?(id)
        }

        collapseBtn.image = ViewerChromeStyle.symbolImage("chevron.up", pointSize: 11, weight: .semibold)
        collapseBtn.target = self
        collapseBtn.action = #selector(collapseClicked)
        collapseBtn.toolTip = "收起"

        panelStack.orientation = .horizontal
        panelStack.alignment = .centerY
        panelStack.spacing = 4
        panelStack.edgeInsets = NSEdgeInsets(top: 0, left: 10, bottom: 0, right: 10)
        panelStack.translatesAutoresizingMaskIntoConstraints = false

        panelContainer.addSubview(panelStack)
        NSLayoutConstraint.activate([
            panelStack.leadingAnchor.constraint(equalTo: panelContainer.leadingAnchor),
            panelStack.trailingAnchor.constraint(equalTo: panelContainer.trailingAnchor),
            panelStack.topAnchor.constraint(equalTo: panelContainer.topAnchor),
            panelStack.bottomAnchor.constraint(equalTo: panelContainer.bottomAnchor),
        ])
        addSubview(panelContainer)
    }

    func update(model: ViewerUIModel, statsText: String) {
        self.showStats = model.showStats
        self.edgePos = max(0.0, min(1.0, model.edgePos))
        self.statsText = statsText
        self.panelDefs = model.panel
        self.displays = model.displays
        rebuildPanelStack()
        updateTabContent()
        layoutInSuperview()
    }

    func updateStats(_ text: String, showStats: Bool) {
        self.statsText = text
        self.showStats = showStats
        panelStatsLabel.stringValue = text
        panelStatsLabel.isHidden = !showStats || text.isEmpty
        updateTabContent()
        layoutInSuperview()
    }

    func collapseNow() {
        cancelCollapseTimer()
        if expanded { setExpanded(false, relayout: true) }
    }

    func setMenuOpen(_ open: Bool) {
        menuOpen = open
        if open {
            cancelCollapseTimer()
        } else if expanded {
            scheduleCollapseIfPointerOutside()
        }
    }

    private func setExpanded(_ on: Bool, relayout: Bool) {
        expanded = on
        tabContainer.isHidden = on
        panelContainer.isHidden = !on
        if !on { cancelCollapseTimer() }
        if relayout { layoutInSuperview() }
        window?.invalidateCursorRects(for: self)
    }

    private func rebuildPanelStack() {
        for v in panelStack.arrangedSubviews {
            panelStack.removeArrangedSubview(v)
            v.removeFromSuperview()
        }
        panelButtons.removeAll()

        panelDisplayTabs.update(displays, short: true)
        panelStack.addArrangedSubview(panelDisplayTabs)
        if !displays.isEmpty { panelStack.setCustomSpacing(10, after: panelDisplayTabs) }

        panelStatsLabel.stringValue = statsText
        panelStatsLabel.isHidden = !showStats || statsText.isEmpty
        panelStack.addArrangedSubview(panelStatsLabel)

        for def in panelDefs {
            let btn = ChromePillButton(toolName: def.tool, label: def.label, darkSurface: true)
            btn.configure(def: def)
            btn.target = self
            btn.action = #selector(panelButtonClicked(_:))
            panelButtons.append(btn)
            panelStack.addArrangedSubview(btn)
        }
        panelStack.addArrangedSubview(collapseBtn)
    }

    private func updateTabContent() {
        let withStats = showStats && !statsText.isEmpty
        tabStatsLabel.stringValue = statsText
        tabStatsLabel.isHidden = !withStats
    }

    func layoutInSuperview() {
        guard let parent = superview else { return }
        let pw = parent.bounds.width
        let ph = parent.bounds.height
        guard pw > 0, ph > 0 else { return }

        if expanded {
            panelStack.layoutSubtreeIfNeeded()
            let fitting = panelStack.fittingSize.width
            let w = min(max(fitting, 320), max(320, pw - 16))
            let h = Self.panelHeight
            let x = Self.left(center: edgePos * pw, width: w, in: pw, margin: 8)
            frame = NSRect(x: x.rounded(), y: ph - h, width: w.rounded(), height: h)
            panelContainer.frame = bounds
        } else {
            let withStats = showStats && !statsText.isEmpty
            let h = withStats ? Self.tabStatsHeight : Self.tabPillHeight
            let w: CGFloat
            if withStats {
                tabStatsLabel.sizeToFit()
                w = min(max(Self.tabPillWidth, ceil(tabStatsLabel.frame.width) + 28), max(Self.tabPillWidth, pw - 16))
            } else {
                w = Self.tabPillWidth
            }
            let x = Self.left(center: edgePos * pw, width: w, in: pw, margin: 0)
            frame = NSRect(x: x.rounded(), y: ph - h, width: w.rounded(), height: h)
            tabContainer.frame = bounds
            if withStats {
                let textW = max(0, w - 24)
                tabStatsLabel.frame = NSRect(x: 8, y: ((h - 15) / 2).rounded(), width: textW, height: 15)
                tabChevron.frame = NSRect(x: w - 16, y: ((h - 10) / 2).rounded(), width: 10, height: 10)
            } else {
                tabChevron.frame = NSRect(x: ((w - 12) / 2).rounded(), y: ((h - 8) / 2).rounded(), width: 12, height: 8)
            }
        }
        window?.invalidateCursorRects(for: self)
    }

    /// `edge_pos` is where the tab's center sits, as a fraction of the screen width (same as
    /// Windows); the tab / panel is kept on screen.
    private static func left(center: CGFloat, width w: CGFloat, in pw: CGFloat, margin: CGFloat) -> CGFloat {
        let lo = margin, hi = max(margin, pw - w - margin)
        return min(hi, max(lo, center - w / 2))
    }

    /// The collapsed tab is one control: its label and chevron must not take the click or drag.
    override func hitTest(_ point: NSPoint) -> NSView? {
        if !isHidden, !expanded, frame.contains(point) { return self }
        return super.hitTest(point)
    }

    override func updateTrackingAreas() {
        if let t = trackingAreaRef { removeTrackingArea(t) }
        let t = NSTrackingArea(rect: .zero, options: [.mouseEnteredAndExited, .activeInKeyWindow, .inVisibleRect], owner: self, userInfo: nil)
        addTrackingArea(t)
        trackingAreaRef = t
        super.updateTrackingAreas()
    }

    override func mouseEntered(with event: NSEvent) {
        cancelCollapseTimer()
    }

    override func mouseExited(with event: NSEvent) {
        guard expanded, !menuOpen else { return }
        startCollapseTimer()
    }

    private func startCollapseTimer() {
        cancelCollapseTimer()
        collapseTimer = Timer.scheduledTimer(withTimeInterval: Self.collapseDelay, repeats: false) { [weak self] _ in
            guard let self, self.expanded, !self.menuOpen else { return }
            self.setExpanded(false, relayout: true)
        }
    }

    private func scheduleCollapseIfPointerOutside() {
        guard let win = window else { return }
        let pt = convert(win.mouseLocationOutsideOfEventStream, from: nil)
        if !bounds.contains(pt) {
            startCollapseTimer()
        }
    }

    private func cancelCollapseTimer() {
        collapseTimer?.invalidate()
        collapseTimer = nil
    }

    // Absorb all mouse/scroll events over the overlay so nothing bubbles up to ViewerView -> remote host.
    override func mouseMoved(with event: NSEvent) {}
    override func rightMouseDown(with event: NSEvent) {}
    override func rightMouseUp(with event: NSEvent) {}
    override func rightMouseDragged(with event: NSEvent) {}
    override func otherMouseDown(with event: NSEvent) {}
    override func otherMouseUp(with event: NSEvent) {}
    override func otherMouseDragged(with event: NSEvent) {}
    override func scrollWheel(with event: NSEvent) {}

    // Tab drag & click handling (collapsed state only; panel buttons handle their own clicks).
    override func mouseDown(with event: NSEvent) {
        guard !expanded else { return }
        dragStartScreenX = NSEvent.mouseLocation.x
        dragStartFrameX = frame.minX
        didDrag = false
    }

    override func mouseDragged(with event: NSEvent) {
        guard !expanded, let parent = superview else { return }
        let dx = NSEvent.mouseLocation.x - dragStartScreenX
        if abs(dx) > 4 { didDrag = true }
        guard didDrag else { return }
        let pw = max(1, parent.bounds.width)
        let x = Self.left(center: dragStartFrameX + dx + frame.width / 2, width: frame.width, in: pw, margin: 0)
        edgePos = max(0.0, min(1.0, (x + frame.width / 2) / pw))
        layoutInSuperview()
    }

    override func mouseUp(with event: NSEvent) {
        guard !expanded else { return }
        if didDrag {
            didDrag = false
            onEdgePosChanged?(edgePos)
        } else {
            setExpanded(true, relayout: true)
        }
    }

    @objc private func panelButtonClicked(_ sender: ChromePillButton) {
        if let kind = sender.menuKind {
            cancelCollapseTimer()
            onMenu?(kind, sender)
        } else if let id = sender.cmdId {
            // UI_SPEC: clicking an action button collapses the panel automatically.
            collapseNow()
            onCommand?(id)
        }
    }

    @objc private func collapseClicked() {
        collapseNow()
    }

    deinit {
        collapseTimer?.invalidate()
    }
}

// MARK: - Centered Click-Through Toast

final class ToastView: NSView {
    private let label = NSTextField(labelWithString: "")
    private var hideTimer: Timer?

    override init(frame frameRect: NSRect) {
        super.init(frame: frameRect)
        wantsLayer = true
        layer?.backgroundColor = NSColor(white: 0.08, alpha: 0.86).cgColor
        layer?.borderColor = NSColor(white: 1.0, alpha: 0.14).cgColor
        layer?.borderWidth = 0.5
        layer?.cornerRadius = 8
        isHidden = true
        alphaValue = 0

        label.font = NSFont.systemFont(ofSize: 13, weight: .medium)
        label.textColor = .white
        label.alignment = .center
        label.lineBreakMode = .byTruncatingTail
        addSubview(label)
    }

    required init?(coder: NSCoder) { fatalError() }

    override func hitTest(_ point: NSPoint) -> NSView? { nil }

    func show(_ text: String, duration: TimeInterval? = nil) {
        hideTimer?.invalidate()
        hideTimer = nil
        if text.isEmpty {
            isHidden = true
            alphaValue = 0
            return
        }
        label.stringValue = text
        layoutInSuperview()
        isHidden = false
        NSAnimationContext.runAnimationGroup { ctx in
            ctx.duration = 0.12
            animator().alphaValue = 1.0
        }
        let secs = duration ?? (text.hasSuffix("…") ? 8.0 : 2.2)
        hideTimer = Timer.scheduledTimer(withTimeInterval: secs, repeats: false) { [weak self] _ in
            guard let self else { return }
            NSAnimationContext.runAnimationGroup({ ctx in
                ctx.duration = 0.25
                self.animator().alphaValue = 0.0
            }, completionHandler: { [weak self] in
                guard let self, self.alphaValue <= 0.01 else { return }
                self.isHidden = true
            })
        }
    }

    func layoutInSuperview() {
        guard let parent = superview else { return }
        label.sizeToFit()
        let maxW = max(120, parent.bounds.width - 40)
        let w = min(maxW, ceil(label.frame.width) + 28)
        let h = ceil(label.frame.height) + 14
        let x = ((parent.bounds.width - w) / 2).rounded()
        // Sit below the height-40 fullscreen edge panel so it never collides.
        let y = max(16, (parent.bounds.height - h - 56).rounded())
        frame = NSRect(x: x, y: y, width: w, height: h)
        label.frame = NSRect(x: 14, y: 7, width: w - 28, height: h - 14)
    }

    deinit {
        hideTimer?.invalidate()
    }
}
