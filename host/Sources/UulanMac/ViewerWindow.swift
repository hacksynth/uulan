import AppKit
import AVFoundation
import CoreGraphics
import QuartzCore

/// Mac keyboard -> PC Set-1 scancodes (the inverse of KeyMap, which the host side uses).
enum ViewerKeys {
    static let toScancode: [UInt16: UInt16] = {
        var m: [UInt16: UInt16] = [:]
        for (sc, kc) in KeyMap.table where m[kc] == nil || sc < m[kc]! { m[kc] = sc }
        // Keys the PC side has twice: what the key on a Mac keyboard means.
        m[0x69] = 0xE037   // F13 sits where Print Screen is
        m[0x6B] = 0x46     // F14 -> Scroll Lock
        m[0x71] = 0xE11D   // F15 -> Pause
        m[0x72] = 0xE052   // Help -> Insert
        m[0x47] = 0x45     // keypad Clear -> Num Lock
        return m
    }()

    /// Device-dependent modifier bits (NX_DEVICE*KEYMASK) by keycode: tells press from release
    /// in flagsChanged.
    static let modifierBits: [UInt16: UInt] = [
        0x3B: 0x0001,   // left control
        0x38: 0x0002,   // left shift
        0x3C: 0x0004,   // right shift
        0x37: 0x0008,   // left command
        0x36: 0x0010,   // right command
        0x3A: 0x0020,   // left option
        0x3D: 0x0040,   // right option
        0x3E: 0x2000,   // right control
    ]

    /// Command <-> Control, so Cmd+C on this Mac is Ctrl+C on a Windows host.
    static func swapCmdCtrl(_ sc: UInt16) -> UInt16 {
        switch sc {
        case 0x1D: return 0xE05B
        case 0xE05B: return 0x1D
        case 0xE01D: return 0xE05C
        case 0xE05C: return 0xE01D
        default: return sc
        }
    }
}

/// The video area: hosts the display layer, fullscreen edge chrome, click-through toast,
/// and maps mouse positions to 0..65535 over the picture.
final class ViewerView: NSView {
    weak var controller: ViewerController?
    let videoLayer: AVSampleBufferDisplayLayer
    let statsLayer = CATextLayer()
    let edgeChrome = EdgeChromeView(frame: .zero)
    let toastView = ToastView(frame: .zero)
    var streamSize = CGSize(width: 16, height: 9) {
        didSet { window?.invalidateCursorRects(for: self) }
    }
    var cursor: NSCursor = .arrow {
        didSet { window?.invalidateCursorRects(for: self) }
    }
    var suppressCursorRects = false {
        didSet { window?.invalidateCursorRects(for: self) }
    }
    private var tracking: NSTrackingArea?

    init(videoLayer: AVSampleBufferDisplayLayer) {
        self.videoLayer = videoLayer
        super.init(frame: .zero)
        wantsLayer = true
        layer?.backgroundColor = CGColor(gray: 0, alpha: 1)
        layer?.addSublayer(videoLayer)

        statsLayer.fontSize = 12
        statsLayer.font = NSFont.monospacedDigitSystemFont(ofSize: 12, weight: .medium)
        statsLayer.foregroundColor = CGColor(gray: 1, alpha: 1)
        statsLayer.backgroundColor = CGColor(gray: 0, alpha: 0.55)
        statsLayer.cornerRadius = 4
        statsLayer.isHidden = true
        layer?.addSublayer(statsLayer)

        edgeChrome.isHidden = true
        addSubview(edgeChrome)
        addSubview(toastView)
    }

    required init?(coder: NSCoder) { fatalError() }

    override var acceptsFirstResponder: Bool { true }
    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }
    override func menu(for event: NSEvent) -> NSMenu? { nil }

    override func layout() {
        super.layout()
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        videoLayer.frame = bounds
        statsLayer.contentsScale = window?.backingScaleFactor ?? 2
        statsLayer.frame = CGRect(x: 8, y: bounds.height - 28, width: min(max(bounds.width - 16, 0), 640), height: 20)
        CATransaction.commit()
        edgeChrome.layoutInSuperview()
        toastView.layoutInSuperview()
    }

    /// Where the picture is drawn (aspect fit).
    var videoRect: CGRect {
        let b = bounds, s = streamSize
        guard s.width > 0, s.height > 0, b.width > 0, b.height > 0 else { return b }
        let k = min(b.width / s.width, b.height / s.height)
        let w = s.width * k, h = s.height * k
        return CGRect(x: b.minX + (b.width - w) / 2, y: b.minY + (b.height - h) / 2, width: w, height: h)
    }

    /// Event position -> 0..65535 over the stream, top-left origin.
    func remotePoint(_ e: NSEvent) -> (UInt16, UInt16) {
        let p = convert(e.locationInWindow, from: nil)
        let r = videoRect
        let fx = max(0, min(1, (p.x - r.minX) / max(r.width, 1)))
        let fy = max(0, min(1, (r.maxY - p.y) / max(r.height, 1)))
        return (UInt16(fx * 65535), UInt16(fy * 65535))
    }

    override func updateTrackingAreas() {
        if let t = tracking { removeTrackingArea(t) }
        let t = NSTrackingArea(rect: .zero, options: [.mouseMoved, .activeInKeyWindow, .inVisibleRect], owner: self, userInfo: nil)
        addTrackingArea(t)
        tracking = t
        super.updateTrackingAreas()
    }

    override func resetCursorRects() {
        guard !suppressCursorRects else { return }
        addCursorRect(videoRect, cursor: cursor)
    }

    override func mouseMoved(with e: NSEvent) { controller?.mouseMoved(e) }
    override func mouseDragged(with e: NSEvent) { controller?.mouseMoved(e) }
    override func rightMouseDragged(with e: NSEvent) { controller?.mouseMoved(e) }
    override func otherMouseDragged(with e: NSEvent) { controller?.mouseMoved(e) }
    override func mouseDown(with e: NSEvent) {
        edgeChrome.collapseNow()
        controller?.mouseButton(e, 0, down: true)
    }
    override func mouseUp(with e: NSEvent) { controller?.mouseButton(e, 0, down: false) }
    override func rightMouseDown(with e: NSEvent) {
        edgeChrome.collapseNow()
        controller?.mouseButton(e, 1, down: true)
    }
    override func rightMouseUp(with e: NSEvent) { controller?.mouseButton(e, 1, down: false) }
    override func otherMouseDown(with e: NSEvent) {
        edgeChrome.collapseNow()
        controller?.mouseButton(e, UInt8(clamping: e.buttonNumber), down: true)
    }
    override func otherMouseUp(with e: NSEvent) { controller?.mouseButton(e, UInt8(clamping: e.buttonNumber), down: false) }
    override func scrollWheel(with e: NSEvent) { controller?.scroll(e) }
}

/// One viewer window: a session to a remote host, its video, sound, cursor, keyboard, clipboard,
/// native titlebar toolbar, fullscreen edge chrome, game mode, and in-place reconnect.
final class ViewerController: NSObject, NSWindowDelegate, NSMenuDelegate {
    private(set) var session: ViewerSession
    private var lastGoodParams: ViewerParams
    private var reconnectGen: UInt64 = 0

    let window: NSWindow
    private let view: ViewerView
    private let renderer: VideoRenderer
    private let toolbarController = ViewerToolbarController()
    private var audio: AudioPlayer?
    private var clipboard: ClipboardSync?

    private var uiModel = ViewerUIModel()
    private var shapes: [UInt32: (hotX: Int, hotY: Int, image: CGImage)] = [:]
    private var cursorId: UInt32?
    private var pressed = Set<UInt16>()
    private var monitor: Any?
    private var appObservers: [NSObjectProtocol] = []
    private var workspaceObserver: NSObjectProtocol?
    private var viewportWork: DispatchWorkItem?
    private var lastViewport = (0, 0)
    private var statsTimer: Timer?
    private var lastStats = (time: UInt64(0), bytes: 0, frames: 0)
    private var lastStatsText = ""
    private var visible = true
    private var closed = false
    private var scrollAcc = (x: 0.0, y: 0.0)

    private(set) var isFullscreen = false
    private(set) var gameMode = false
    private var pendingMinimize = false
    private var mouseLocked = false
    private var cursorHidden = false
    private var ignoreNextWarpDelta = false
    private var menuOpen = false
    private var activeMenu: NSMenu?

    var swapCmdCtrl: Bool {
        didSet { if swapCmdCtrl != oldValue { releaseKeys() } }
    }
    var showStats = false {
        didSet { updateStatsDisplay() }
    }
    var showToolbar = true {
        didSet { updateChromeVisibility(); updateStatsDisplay() }
    }
    var edgePos: CGFloat = 0.5

    /// Called once, after the window closed: nil when the user closed it, else why it ended.
    var onClosed: ((String?) -> Void)?
    var onCommand: ((UInt32) -> Void)?
    var onEdgePos: ((CGFloat) -> Void)?
    var onWindowState: ((Bool, Bool) -> Void)?
    var onReconnected: ((ViewerInfo) -> Void)?
    var onReconnectFailed: ((String, Bool) -> Void)?

    private var closeReason: String?
    private let startFullscreen: Bool

    init(session: ViewerSession, swapPref: Bool = true, showStats: Bool = false, fullscreen: Bool = false,
         showToolbar: Bool = true, edgePos: CGFloat = 0.5) {
        self.session = session
        self.lastGoodParams = session.params
        let info = session.info
        // Cmd+C should mean Ctrl+C on Windows; a Mac host takes Command as it is.
        self.swapCmdCtrl = swapPref && info.hostOS == P.osWindows
        self.startFullscreen = fullscreen
        self.showToolbar = showToolbar
        self.edgePos = max(0.0, min(1.0, edgePos))

        renderer = VideoRenderer(hevc: info.hevc) { [weak session] in session?.requestKeyframeThrottled() }
        view = ViewerView(videoLayer: renderer.layer)
        let sw = CGFloat(max(info.width, 16)), sh = CGFloat(max(info.height, 9))
        view.streamSize = CGSize(width: sw, height: sh)

        let vf = (NSScreen.main ?? NSScreen.screens[0]).visibleFrame
        let k = min(1, vf.width * 0.85 / sw, (vf.height - 28) * 0.85 / sh)
        let rect = NSRect(x: 0, y: 0, width: (sw * k).rounded(), height: (sh * k).rounded())
        window = NSWindow(contentRect: rect, styleMask: [.titled, .closable, .miniaturizable, .resizable],
                          backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        window.title = info.hostName
        window.toolbar = toolbarController.toolbar
        window.toolbarStyle = .unifiedCompact
        window.contentView = view
        window.contentAspectRatio = NSSize(width: sw, height: sh)
        window.contentMinSize = NSSize(width: 320, height: 320 * sh / sw)
        window.collectionBehavior = [.fullScreenPrimary]
        window.acceptsMouseMovedEvents = true
        window.backgroundColor = .black
        super.init()

        window.delegate = self
        view.controller = self
        self.showStats = showStats

        toolbarController.onCommand = { [weak self] id in self?.emitCommand(id) }
        toolbarController.onMenu = { [weak self] kind, anchor in self?.popupMenu(kind: kind, anchor: anchor) }

        view.edgeChrome.onCommand = { [weak self] id in self?.emitCommand(id) }
        view.edgeChrome.onMenu = { [weak self] kind, anchor in self?.popupMenu(kind: kind, anchor: anchor) }
        view.edgeChrome.onEdgePosChanged = { [weak self] pos in
            guard let self else { return }
            self.edgePos = pos
            self.onEdgePos?(pos)
        }

        wireSessionCallbacks(session)
        updateChromeVisibility()
        updateStatsDisplay()
    }

    func show() {
        window.center()
        NSApp.activate(ignoringOtherApps: true)
        window.makeKeyAndOrderFront(nil)
        window.makeFirstResponder(view)
        if startFullscreen { DispatchQueue.main.async { [weak self] in self?.toggleFullScreen() } }

        monitor = NSEvent.addLocalMonitorForEvents(matching: [.keyDown, .keyUp, .flagsChanged]) { [weak self] e in
            guard let self, !self.closed, !self.menuOpen, e.window === self.window, self.window.isKeyWindow else { return e }
            return self.handleKey(e) ? nil : e
        }
        let nc = NotificationCenter.default
        appObservers.append(nc.addObserver(forName: NSApplication.didResignActiveNotification, object: nil, queue: .main) { [weak self] _ in
            self?.releaseKeys()
            self?.unlockMouse()
        })
        workspaceObserver = NSWorkspace.shared.notificationCenter.addObserver(
            forName: NSWorkspace.activeSpaceDidChangeNotification, object: nil, queue: .main
        ) { [weak self] _ in
            guard let self else { return }
            if !self.window.isKeyWindow || !self.window.isOnActiveSpace { self.unlockMouse() }
        }

        session.start()
        lastStats = (Clock.nowUs(), 0, 0)
        statsTimer = Timer.scheduledTimer(withTimeInterval: 1, repeats: true) { [weak self] _ in self?.updateStats() }
        scheduleViewport(delay: 0.05)
        log("viewer: connected to \(session.info.hostName) (\(session.info.osName)) \(session.info.width)x\(session.info.height) " +
            "@ \(session.info.fps) fps, \(session.info.kbps / 1000) Mbit/s, \(session.info.hevc ? "HEVC" : "H.264")")
    }

    // MARK: UI model, menus, toast, combos (from Rust session_ui)

    func applyUI(json: String) {
        guard !closed, let model = ViewerUIModel.parse(json: json) else { return }
        uiModel = model
        showStats = model.showStats
        showToolbar = model.showToolbar
        edgePos = model.edgePos
        swapCmdCtrl = model.swapCtrlCmd
        toolbarController.update(model: model)
        view.edgeChrome.update(model: model, statsText: lastStatsText)
        updateChromeVisibility()
        updateStatsDisplay()
    }

    func showToast(_ text: String) {
        guard !closed else { return }
        view.toastView.show(text)
    }

    /// Sends a remote key combo verbatim (press in order, release in reverse), bypassing swapCmdCtrl.
    func sendCombo(_ scancodes: [UInt16]) {
        guard !closed, !scancodes.isEmpty else { return }
        for sc in scancodes { session.key(sc, down: true) }
        for sc in scancodes.reversed() { session.key(sc, down: false) }
    }

    func openFullMenu() {
        guard !closed else { return }
        if isFullscreen {
            if !view.edgeChrome.isHidden {
                popupMenu(kind: "full", anchor: view.edgeChrome)
            } else {
                popupMenu(kind: "full", at: NSPoint(x: view.bounds.midX, y: view.bounds.height - 8), in: view)
            }
        } else if let moreBtn = toolbarController.buttonView(for: "more"), moreBtn.window === window {
            popupMenu(kind: "full", anchor: moreBtn)
        } else {
            popupMenu(kind: "full", at: NSPoint(x: max(16, view.bounds.width - 220), y: view.bounds.height - 8), in: view)
        }
    }

    private func popupMenu(kind: String, anchor: NSView) {
        let pt = NSPoint(x: 0, y: anchor.isFlipped ? anchor.bounds.height + 4 : -4)
        popupMenu(kind: kind, at: pt, in: anchor)
    }

    private func popupMenu(kind: String, at point: NSPoint, in anchor: NSView) {
        guard !closed, !menuOpen, let entries = uiModel.menus[kind], !entries.isEmpty else { return }
        let menu = ViewerMenuBuilder.build(entries: entries, target: self, action: #selector(menuItemClicked(_:)), delegate: self)
        menuOpen = true
        activeMenu = menu
        releaseKeys()
        unlockMouse()
        view.edgeChrome.setMenuOpen(true)

        let selected = menu.popUp(positioning: nil, at: point, in: anchor)

        activeMenu = nil
        menuOpen = false
        view.edgeChrome.setMenuOpen(false)
        if selected && isFullscreen {
            view.edgeChrome.collapseNow()
        }
        if !closed {
            window.makeFirstResponder(view)
            if gameMode && window.isKeyWindow { lockMouse() }
        }
    }

    @objc private func menuItemClicked(_ sender: NSMenuItem) {
        let tag = sender.tag
        guard tag > 0 else { return }
        emitCommand(UInt32(tag))
    }

    private func emitCommand(_ id: UInt32) {
        if let onCommand {
            onCommand(id)
            return
        }
        // Fallback if opened without a Rust UI controller.
        switch id {
        case 1500: toggleFullScreen()
        case 1501: setGameMode(!gameMode)
        case 1507: showStats.toggle()
        case 1508: showToolbar.toggle()
        case 1700: minimize()
        case 1701: window.performClose(nil)
        case 1702: refresh()
        default: break
        }
    }

    // MARK: game mode & mouse lock

    func setGameMode(_ on: Bool) {
        guard !closed else { return }
        let changed = (gameMode != on)
        gameMode = on
        view.suppressCursorRects = on
        if on {
            view.edgeChrome.collapseNow()
            if window.isKeyWindow && !menuOpen { lockMouse() }
        } else {
            unlockMouse()
            applyCursor()
        }
        updateChromeVisibility()
        updateStatsDisplay()
        if changed {
            onWindowState?(isFullscreen, gameMode)
        }
    }

    private func warpCursorToCenter() {
        let viewCenter = view.convert(NSPoint(x: view.bounds.midX, y: view.bounds.midY), to: nil)
        let screenPt = window.convertPoint(toScreen: viewCenter)
        let primaryH = CGDisplayBounds(CGMainDisplayID()).height
        let cgPt = CGPoint(x: screenPt.x, y: primaryH - screenPt.y)
        ignoreNextWarpDelta = true
        CGWarpMouseCursorPosition(cgPt)
    }

    private func lockMouse() {
        guard !closed, gameMode, window.isKeyWindow, !menuOpen else { return }
        warpCursorToCenter()
        if !mouseLocked {
            CGAssociateMouseAndMouseCursorPosition(0)
            mouseLocked = true
        }
        if !cursorHidden {
            NSCursor.hide()
            cursorHidden = true
        }
    }

    private func unlockMouse() {
        if mouseLocked {
            CGAssociateMouseAndMouseCursorPosition(1)
            mouseLocked = false
        }
        if cursorHidden {
            NSCursor.unhide()
            cursorHidden = false
        }
    }

    // MARK: live clipboard toggle & in-place reconnect

    func setClipboardEnabled(_ on: Bool) {
        guard !closed else { return }
        if on {
            if clipboard == nil {
                let c = ClipboardSync(send: { [weak self] text in self?.session.clipboard(text) })
                c.start()
                clipboard = c
            }
        } else {
            clipboard?.stop()
            clipboard = nil
        }
    }

    private func wireSessionCallbacks(_ s: ViewerSession) {
        s.onFrame = { [renderer] f in renderer.push(f) }
        if s.info.audio {
            let a = AudioPlayer()
            if a.start() {
                audio = a
                s.onAudio = { [a] seq, rate, ch, pcm in a.push(seq: seq, rate: rate, channels: ch, pcm: pcm) }
            }
        }
        if s.info.clipboard {
            let c = ClipboardSync(send: { [weak self] text in self?.session.clipboard(text) })
            c.start()
            clipboard = c
        }
        s.onEvent = { [weak self, weak s] ev in
            DispatchQueue.main.async {
                guard let self, let s, self.session === s else { return }
                self.handle(ev)
            }
        }
    }

    private func detachCurrentSession() {
        let old = session
        old.onFrame = nil
        old.onAudio = nil
        old.onEvent = nil
        releaseKeys()
        audio?.stop()
        audio = nil
        clipboard?.stop()
        clipboard = nil
        old.close()
    }

    private func attachNewSession(_ next: ViewerSession) {
        session = next
        let info = next.info
        renderer.reset(hevc: info.hevc) { [weak next] in next?.requestKeyframeThrottled() }
        let sw = CGFloat(max(info.width, 16)), sh = CGFloat(max(info.height, 9))
        view.streamSize = CGSize(width: sw, height: sh)
        if !isFullscreen {
            window.contentAspectRatio = NSSize(width: sw, height: sh)
            window.contentMinSize = NSSize(width: 320, height: 320 * sh / sw)
        }
        window.title = info.hostName
        shapes.removeAll()
        cursorId = nil
        lastViewport = (0, 0)
        lastStats = (Clock.nowUs(), 0, 0)

        wireSessionCallbacks(next)
        next.start()
        scheduleViewport(delay: 0.05)
        if !visible { next.visibility(false) }
        if gameMode && window.isKeyWindow && !menuOpen { lockMouse() }
        log("viewer: reconnected to \(info.hostName) (\(info.osName)) \(info.width)x\(info.height) " +
            "@ \(info.fps) fps, \(info.kbps / 1000) Mbit/s, \(info.hevc ? "HEVC" : "H.264")")
    }

    /// Reconnects in place without closing the window; rolls back to lastGoodParams on failure.
    func reconnect(to newParams: ViewerParams) {
        guard !closed else { return }
        reconnectGen &+= 1
        let gen = reconnectGen
        var fallback = lastGoodParams
        // The window stays: the host can start the stream at its size right away.
        let px = view.convertToBacking(view.bounds).size
        let vp = (width: Int(px.width.rounded()), height: Int(px.height.rounded()))
        var attempt = newParams
        if vp.width >= 64, vp.height >= 64 {
            attempt.viewport = vp
            fallback.viewport = vp
        }
        detachCurrentSession()

        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            do {
                let next = try ViewerSession.connect(attempt)
                DispatchQueue.main.async {
                    guard let self, !self.closed, self.reconnectGen == gen else {
                        next.close()
                        return
                    }
                    self.lastGoodParams = newParams
                    self.attachNewSession(next)
                    self.onReconnected?(next.info)
                }
            } catch {
                let errMsg = "\(error)"
                log("viewer: reconnect failed: \(errMsg), rolling back")
                DispatchQueue.main.async {
                    guard let self, !self.closed, self.reconnectGen == gen else { return }
                    DispatchQueue.global(qos: .userInitiated).async { [weak self] in
                        do {
                            let restored = try ViewerSession.connect(fallback)
                            DispatchQueue.main.async {
                                guard let self, !self.closed, self.reconnectGen == gen else {
                                    restored.close()
                                    return
                                }
                                self.attachNewSession(restored)
                                self.onReconnectFailed?(errMsg, true)
                            }
                        } catch {
                            let err2 = "\(error)"
                            log("viewer: rollback reconnect also failed: \(err2)")
                            DispatchQueue.main.async {
                                guard let self, !self.closed, self.reconnectGen == gen else { return }
                                self.onReconnectFailed?(errMsg, false)
                                self.disconnected("新设置无法生效且恢复连接失败：\(errMsg)")
                            }
                        }
                    }
                }
            }
        }
    }

    // MARK: session events (main thread)

    private func handle(_ ev: ViewerEvent) {
        guard !closed else { return }
        switch ev {
        case let .cursorShape(id, hx, hy, w, h, bgra):
            // A new shape is also the current one; CursorSet only re-selects a cached shape.
            if let img = Self.cursorImage(w: w, h: h, bgra: bgra) {
                shapes[id] = (hx, hy, img)
                cursorId = id
                applyCursor()
            }
        case let .cursorSet(id):
            cursorId = id
            applyCursor()
        case let .clipboard(text):
            clipboard?.apply(text)
        case let .streamSize(w, h, _):
            view.streamSize = CGSize(width: max(w, 1), height: max(h, 1))
            applyCursor()
        case let .closed(reason):
            disconnected(reason)
        }
    }

    /// Straight-alpha BGRA (what both hosts send) -> CGImage.
    private static func cursorImage(w: Int, h: Int, bgra: [UInt8]) -> CGImage? {
        guard w > 0, h > 0, bgra.count == w * h * 4, let provider = CGDataProvider(data: Data(bgra) as CFData) else { return nil }
        let info = CGBitmapInfo(rawValue: CGImageAlphaInfo.first.rawValue | CGBitmapInfo.byteOrder32Little.rawValue)
        return CGImage(width: w, height: h, bitsPerComponent: 8, bitsPerPixel: 32, bytesPerRow: w * 4,
                       space: CGColorSpace(name: CGColorSpace.sRGB) ?? CGColorSpaceCreateDeviceRGB(), bitmapInfo: info,
                       provider: provider, decode: nil, shouldInterpolate: true, intent: .defaultIntent)
    }

    /// Host cursors come in stream pixels: scale them like the picture.
    private func applyCursor() {
        guard !gameMode, let id = cursorId, let s = shapes[id] else { return }
        let k = view.videoRect.width / max(view.streamSize.width, 1)
        let size = NSSize(width: max(1, CGFloat(s.image.width) * k), height: max(1, CGFloat(s.image.height) * k))
        let c = NSCursor(image: NSImage(cgImage: s.image, size: size),
                         hotSpot: NSPoint(x: CGFloat(s.hotX) * k, y: CGFloat(s.hotY) * k))
        view.cursor = c
        let p = view.convert(window.mouseLocationOutsideOfEventStream, from: nil)
        if window.isKeyWindow && view.videoRect.contains(p) {
            // Don't override arrow cursor when hovering over the fullscreen edge chrome.
            if view.edgeChrome.isHidden || !view.edgeChrome.frame.contains(p) {
                c.set()
            }
        }
    }

    /// The host ended the session (or the network did): the app's main window shows why.
    private func disconnected(_ reason: String) {
        log("viewer: \(reason)")
        audio?.stop()
        closeReason = reason
        window.close()
    }

    /// Ends the session from the app (its 断开 button or the menu).
    func close() { window.close() }

    // MARK: input

    private func handleKey(_ e: NSEvent) -> Bool {
        switch e.type {
        case .flagsChanged:
            if e.keyCode == 0x39 {
                // Caps Lock reports each toggle once: a tap toggles it on the host too.
                sendKey(0x3A, down: true)
                sendKey(0x3A, down: false)
            } else if let bit = ViewerKeys.modifierBits[e.keyCode], let sc = ViewerKeys.toScancode[e.keyCode] {
                sendKey(sc, down: e.modifierFlags.rawValue & bit != 0)
            }
            return true
        case .keyDown:
            if hotkey(e) { return true }
            if let sc = ViewerKeys.toScancode[e.keyCode] { sendKey(sc, down: true, isRepeat: e.isARepeat) }
            return true
        case .keyUp:
            if let sc = ViewerKeys.toScancode[e.keyCode] { sendKey(sc, down: false) }
            return true
        default:
            return false
        }
    }

    private func sendKey(_ sc0: UInt16, down: Bool, isRepeat: Bool = false) {
        let sc = swapCmdCtrl ? ViewerKeys.swapCmdCtrl(sc0) : sc0
        if down {
            pressed.insert(sc)
            session.key(sc, down: true, isRepeat: isRepeat)
        } else if pressed.remove(sc) != nil {
            session.key(sc, down: false)
        }
    }

    /// Control+Option+Shift + F / G / O / T / S / M / Q stay on this Mac (same 7 hotkeys as Windows).
    private func hotkey(_ e: NSEvent) -> Bool {
        guard e.modifierFlags.intersection([.control, .option, .shift, .command]) == [.control, .option, .shift] else { return false }
        let cmdId: UInt32?
        switch e.keyCode {
        case 0x03: cmdId = 1500   // F: Fullscreen
        case 0x05: cmdId = 1501   // G: Game mode
        case 0x1F: cmdId = 0      // O: OpenMenu (local)
        case 0x11: cmdId = 1508   // T: Toggle fullscreen edge toolbar
        case 0x01: cmdId = 1507   // S: Stats
        case 0x2E: cmdId = 1700   // M: Minimize
        case 0x0C: cmdId = 1701   // Q: Disconnect
        default: return false
        }
        guard !e.isARepeat else { return true }
        releaseKeys()
        if let id = cmdId {
            if id == 0 {
                openFullMenu()
            } else {
                emitCommand(id)
            }
        }
        return true
    }

    private func releaseKeys() {
        for sc in pressed { session.key(sc, down: false) }
        pressed.removeAll()
        session.releaseAll()
    }

    func mouseMoved(_ e: NSEvent) {
        if mouseLocked {
            if ignoreNextWarpDelta {
                ignoreNextWarpDelta = false
                return
            }
            let dx = Int16(clamping: Int(e.deltaX.rounded()))
            let dy = Int16(clamping: Int(e.deltaY.rounded()))
            if dx != 0 || dy != 0 { session.mouseRelative(dx: dx, dy: dy) }
            return
        }
        if !view.edgeChrome.isHidden && view.edgeChrome.frame.contains(view.convert(e.locationInWindow, from: nil)) {
            return
        }
        let (x, y) = view.remotePoint(e)
        session.mouseMove(x, y)
    }

    func mouseButton(_ e: NSEvent, _ b: UInt8, down: Bool) {
        guard b < 5 else { return }
        if mouseLocked {
            session.mouseButton(b, down: down, 0, 0, atCurrent: true)
            return
        }
        let (x, y) = view.remotePoint(e)
        session.mouseButton(b, down: down, x, y, atCurrent: false)
    }

    /// To 1/120 notches: a wheel line is one notch; trackpad pixels use the inverse of the Mac
    /// host's 0.4 px per unit, so Mac -> Mac scrolls 1:1.
    func scroll(_ e: NSEvent) {
        let k = e.hasPreciseScrollingDeltas ? 2.5 : 120.0
        scrollAcc.x += -Double(e.scrollingDeltaX) * k
        scrollAcc.y += Double(e.scrollingDeltaY) * k
        let ix = Int16(clamping: Int(scrollAcc.x.rounded(.towardZero)))
        let iy = Int16(clamping: Int(scrollAcc.y.rounded(.towardZero)))
        scrollAcc.x -= Double(ix)
        scrollAcc.y -= Double(iy)
        if ix != 0 || iy != 0 { session.scroll(dx: ix, dy: iy) }
    }

    // MARK: window & chrome

    func toggleFullScreen() { window.toggleFullScreen(nil) }

    /// In macOS fullscreen, `miniaturize(nil)` is a no-op: exit fullscreen first, then minimize.
    func minimize() {
        guard !closed else { return }
        if isFullscreen {
            pendingMinimize = true
            window.toggleFullScreen(nil)
        } else {
            window.miniaturize(nil)
        }
    }

    func refresh() { session.requestKeyframe() }

    private func updateChromeVisibility() {
        let showEdge = isFullscreen && showToolbar && !gameMode
        view.edgeChrome.isHidden = !showEdge
        if !showEdge {
            view.edgeChrome.collapseNow()
        } else {
            view.edgeChrome.layoutInSuperview()
        }
    }

    private func updateStatsDisplay() {
        toolbarController.updateStats(lastStatsText, showStats: showStats, gameMode: gameMode)
        view.edgeChrome.updateStats(lastStatsText, showStats: showStats)
        // Fallback top-left overlay only when stats are enabled but both titlebar and edge tab are absent.
        let useFallbackOverlay = showStats && (gameMode || (isFullscreen && !showToolbar)) && !lastStatsText.isEmpty
        view.statsLayer.isHidden = !useFallbackOverlay
        if useFallbackOverlay {
            view.statsLayer.string = " \(lastStatsText) "
        }
    }

    private func scheduleViewport(delay: Double = 0.3) {
        viewportWork?.cancel()
        let w = DispatchWorkItem { [weak self] in self?.sendViewport() }
        viewportWork = w
        DispatchQueue.main.asyncAfter(deadline: .now() + delay, execute: w)
    }

    /// The host streams at most the window's size in physical pixels.
    private func sendViewport() {
        guard !closed else { return }
        let px = view.convertToBacking(view.bounds).size
        let v = (Int(px.width.rounded()), Int(px.height.rounded()))
        guard v.0 > 0, v.1 > 0, v != lastViewport else { return }
        lastViewport = v
        session.viewport(v.0, v.1)
    }

    private func updateStats() {
        guard !closed else { return }
        let st = session.stats()
        let now = Clock.nowUs()
        let dt = max(Double(now &- lastStats.time) / 1e6, 0.001)
        let fps = Double(max(0, st.frames - lastStats.frames)) / dt
        let mbps = Double(max(0, st.bytes - lastStats.bytes)) * 8 / dt / 1e6
        lastStats = (now, st.bytes, st.frames)
        _ = renderer.takeShown()

        let w = Int(view.streamSize.width)
        let h = Int(view.streamSize.height)
        let codec = session.info.hevc ? "HEVC" : "H.264"
        let rttMs = Double(st.rttUs) / 1000.0
        let rttStr = rttMs < 1.0 && rttMs > 0 ? String(format: "%.1f", rttMs) : String(format: "%.0f", rttMs)
        let mbpsStr = mbps < 10.0 ? String(format: "%.1f", mbps) : String(format: "%.0f", mbps)
        // UI_SPEC.md: 宽×高 编码 · N fps · RTT N ms · N Mbit/s
        lastStatsText = String(format: "%d×%d %@ · %.0f fps · RTT %@ ms · %@ Mbit/s", w, h, codec, fps, rttStr, mbpsStr)
        updateStatsDisplay()
    }

    // MARK: NSWindowDelegate

    func window(_ window: NSWindow, willUseFullScreenPresentationOptions proposedOptions: NSApplication.PresentationOptions) -> NSApplication.PresentationOptions {
        // Hide Dock and menu bar completely without edge auto-popup so screen edges stay usable for remote OS UI.
        [.fullScreen, .hideDock, .hideMenuBar]
    }

    func windowWillEnterFullScreen(_ notification: Notification) {
        window.toolbar?.isVisible = false
    }

    func windowDidFailToEnterFullScreen(_ window: NSWindow) {
        window.toolbar?.isVisible = true
    }

    func windowDidEnterFullScreen(_ notification: Notification) {
        isFullscreen = true
        updateChromeVisibility()
        updateStatsDisplay()
        scheduleViewport(delay: 0.05)
        if gameMode && window.isKeyWindow && !menuOpen { lockMouse() }
        onWindowState?(true, gameMode)
    }

    func windowDidExitFullScreen(_ notification: Notification) {
        isFullscreen = false
        window.toolbar?.isVisible = true
        view.edgeChrome.collapseNow()
        updateChromeVisibility()
        updateStatsDisplay()
        scheduleViewport(delay: 0.05)
        if gameMode && window.isKeyWindow && !menuOpen { lockMouse() }
        onWindowState?(false, gameMode)
        if pendingMinimize {
            pendingMinimize = false
            window.miniaturize(nil)
        }
    }

    func windowDidResize(_ notification: Notification) {
        scheduleViewport()
        applyCursor()
        view.edgeChrome.layoutInSuperview()
        view.toastView.layoutInSuperview()
    }

    func windowDidChangeBackingProperties(_ notification: Notification) {
        scheduleViewport()
        applyCursor()
    }

    func windowDidChangeOcclusionState(_ notification: Notification) {
        let v = window.occlusionState.contains(.visible)
        if v != visible {
            visible = v
            session.visibility(v)
        }
    }

    func windowWillMiniaturize(_ notification: Notification) {
        releaseKeys()
        unlockMouse()
    }

    func windowDidBecomeKey(_ notification: Notification) {
        if gameMode && !menuOpen { lockMouse() }
    }

    func windowDidResignKey(_ notification: Notification) {
        releaseKeys()
        unlockMouse()
    }

    func windowWillClose(_ notification: Notification) {
        guard !closed else { return }
        closed = true
        reconnectGen &+= 1
        unlockMouse()
        if let m = monitor { NSEvent.removeMonitor(m) }
        monitor = nil
        for o in appObservers { NotificationCenter.default.removeObserver(o) }
        appObservers.removeAll()
        if let wo = workspaceObserver {
            NSWorkspace.shared.notificationCenter.removeObserver(wo)
            workspaceObserver = nil
        }
        statsTimer?.invalidate()
        statsTimer = nil
        viewportWork?.cancel()
        session.onFrame = nil
        session.onAudio = nil
        session.onEvent = nil
        session.close()
        audio?.stop()
        audio = nil
        clipboard?.stop()
        clipboard = nil
        log("viewer: closed \(session.info.hostName)")
        // Not from inside the window's own close: the registry holds the last reference to us.
        let cb = onClosed
        onClosed = nil
        DispatchQueue.main.async { cb?(self.closeReason) }
    }

    deinit {
        unlockMouse()
    }
}
