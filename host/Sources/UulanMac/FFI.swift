import AppKit
import Foundation
import SystemConfiguration
import VideoToolbox

// C interface for the Rust `uulan` app (client/src/mac). The app owns NSApplication (GPUI);
// this library adds the host and the viewer windows to it. Strings are UTF-8 C strings; the
// ones returned here are malloc'd and freed with ls_free. Events go to a C callback as one JSON
// object each, from any thread.

public typealias LSEventCallback = @convention(c) (UnsafeMutableRawPointer?, UnsafePointer<CChar>?) -> Void

private func cString(_ s: String) -> UnsafeMutablePointer<CChar>? { strdup(s) }

private func emit(_ cb: LSEventCallback, _ ctx: UnsafeMutableRawPointer?, _ obj: [String: Any]) {
    guard let data = try? JSONSerialization.data(withJSONObject: obj) else { return }
    String(decoding: data, as: UTF8.self).withCString { cb(ctx, $0) }
}

private func onMain(_ f: @escaping () -> Void) {
    if Thread.isMainThread { f() } else { DispatchQueue.main.async(execute: f) }
}

@_cdecl("ls_free")
public func ls_free(_ p: UnsafeMutablePointer<CChar>?) { free(p) }

@_cdecl("ls_init")
public func ls_init() {
    redirectOutputIfDetached()
    setvbuf(stdout, nil, _IOLBF, 0)
    AwdlGuard.shared.restoreLeftover()
}

/// Started as uulan.app (Finder, a login item, `open`), stdout / stderr lead nowhere: they
/// go to ~/Library/Logs/uulan/host.log instead (the previous run's kept as host.old.log).
/// Started from a terminal they stay where they are.
private func redirectOutputIfDetached() {
    guard isatty(STDERR_FILENO) == 0, Bundle.main.bundleURL.pathExtension == "app" else { return }
    let dir = FileManager.default.homeDirectoryForCurrentUser.appendingPathComponent("Library/Logs/uulan")
    try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
    let path = dir.appendingPathComponent("host.log").path
    _ = rename(path, dir.appendingPathComponent("host.old.log").path)
    let fd = open(path, O_WRONLY | O_CREAT | O_TRUNC | O_APPEND, 0o644)
    guard fd >= 0 else { return }
    dup2(fd, STDOUT_FILENO)
    dup2(fd, STDERR_FILENO)
    if fd > STDERR_FILENO { close(fd) }
}

@_cdecl("ls_computer_name")
public func ls_computer_name() -> UnsafeMutablePointer<CChar>? { cString(computerName()) }

/// "192.168.1.20 (en0)\n10.0.0.5 (en1)"
@_cdecl("ls_local_addresses")
public func ls_local_addresses() -> UnsafeMutablePointer<CChar>? { cString(localIPv4s().joined(separator: "\n")) }

/// Wired / Wi-Fi interfaces by BSD name: "en0=1\nen1=2" (1 wired, 2 Wi-Fi).
@_cdecl("ls_interface_kinds")
public func ls_interface_kinds() -> UnsafeMutablePointer<CChar>? {
    var lines: [String] = []
    if let all = SCNetworkInterfaceCopyAll() as? [SCNetworkInterface] {
        for i in all {
            guard let bsd = SCNetworkInterfaceGetBSDName(i) as String?, let type = SCNetworkInterfaceGetInterfaceType(i) else { continue }
            if CFEqual(type, kSCNetworkInterfaceTypeIEEE80211) { lines.append("\(bsd)=2") }
            else if CFEqual(type, kSCNetworkInterfaceTypeEthernet) { lines.append("\(bsd)=1") }
        }
    }
    return cString(lines.joined(separator: "\n"))
}

@_cdecl("ls_hevc_decode_supported")
public func ls_hevc_decode_supported() -> Bool { VTIsHardwareDecodeSupported(kCMVideoCodecType_HEVC) }

// MARK: permissions

/// Bit 0: Screen Recording, bit 1: Accessibility.
@_cdecl("ls_permissions")
public func ls_permissions() -> UInt32 {
    (HostPermissions.screenRecording ? 1 : 0) | (HostPermissions.accessibility ? 2 : 0)
}

@_cdecl("ls_request_permissions")
public func ls_request_permissions() { onMain { HostPermissions.request() } }

/// 0 Screen Recording, 1 Accessibility.
@_cdecl("ls_open_permission_settings")
public func ls_open_permission_settings(_ kind: Int32) { onMain { HostPermissions.openSettings(kind) } }

// MARK: host

private var macHost: MacHost?

/// Starts the host (main thread). Returns NULL on success, else the error (free with ls_free).
/// Events: {"event":"host_status","peer":"…"|null}. Calling it again only replaces the password
/// and callback and turns it on.
@_cdecl("ls_host_start")
public func ls_host_start(_ port: UInt16, _ password: UnsafePointer<CChar>, _ cb: LSEventCallback,
                          _ ctx: UnsafeMutableRawPointer?) -> UnsafeMutablePointer<CChar>? {
    let pw = String(cString: password)
    let host: MacHost
    if let h = macHost {
        h.server.password = pw
        host = h
    } else {
        HostPermissions.request()
        var opts = HostOptions()
        opts.port = port
        do {
            host = try MacHost.start(opts: opts, password: pw)
        } catch {
            return cString("\(error)")
        }
        macHost = host
    }
    host.server.onStatus = { s in
        var peer: Any = NSNull()
        if let s {
            peer = "\(s.peer) · \(s.width)×\(s.height) @ \(s.fps) fps · \(s.displayName)"
        }
        emit(cb, ctx, ["event": "host_status", "peer": peer])
    }
    host.enabled = true
    return nil
}

/// Off: stops answering and ends the current session (sockets stay bound).
@_cdecl("ls_host_stop")
public func ls_host_stop() {
    guard let h = macHost else { return }
    h.enabled = false
}

@_cdecl("ls_host_disconnect")
public func ls_host_disconnect() { macHost?.server.disconnectCurrent() }

@_cdecl("ls_host_set_password")
public func ls_host_set_password(_ password: UnsafePointer<CChar>) {
    macHost?.server.password = String(cString: password)
}

/// Before quitting: tells the viewer goodbye and closes the telemetry log.
@_cdecl("ls_host_shutdown")
public func ls_host_shutdown() { macHost?.server.shutdown() }

// MARK: viewer

/// One viewer window per handle, from "connecting" to closed. Main thread only after init.
private final class ViewerSlot {
    let cb: LSEventCallback
    let ctx: UnsafeMutableRawPointer?
    var controller: ViewerController?
    var cancelled = false
    var finished = false

    init(cb: LSEventCallback, ctx: UnsafeMutableRawPointer?) {
        self.cb = cb
        self.ctx = ctx
    }

    /// Emits a non-terminal event; suppressed once `finish()` has freed Rust's ctx.
    func emitEvent(_ obj: [String: Any]) {
        guard !finished else { return }
        emit(cb, ctx, obj)
    }

    /// The last event for this handle; ctx may be freed once it returns.
    func finish(_ error: String?, swap: Bool?, stats: Bool?, edgePos: CGFloat? = nil, fullscreen: Bool? = nil) {
        guard !finished else { return }
        finished = true
        var o: [String: Any] = ["event": "closed", "error": error ?? NSNull()]
        if let swap { o["swap_ctrl_cmd"] = swap }
        if let stats { o["show_stats"] = stats }
        if let edgePos { o["edge_pos"] = Double(edgePos) }
        if let fullscreen { o["fullscreen"] = fullscreen }
        emit(cb, ctx, o)
    }
}

private var viewerSlots: [UInt64: ViewerSlot] = [:]   // main thread only
private var nextViewer: UInt64 = 1
private let viewerIdLock = NSLock()

private func parseViewerParams(_ obj: [String: Any]) -> ViewerParams? {
    guard let host = obj["host"] as? String, let password = obj["password"] as? String else { return nil }
    func int(_ k: String, _ d: Int) -> Int { (obj[k] as? NSNumber)?.intValue ?? d }
    func bool(_ k: String, _ d: Bool) -> Bool { (obj[k] as? NSNumber)?.boolValue ?? d }
    var p = ViewerParams(host: host, port: UInt16(clamping: int("port", 47800)), password: password)
    p.width = int("width", 0)
    p.height = int("height", 0)
    p.fps = int("fps", 60)
    p.kbps = int("kbps", 50_000)
    p.hevc = bool("hevc", false)
    p.audio = bool("audio", true)
    p.clipboard = bool("clipboard", true)
    p.displayId = UInt32(clamping: int("display_id", 0))
    p.cursorInVideo = bool("cursor_in_video", false)
    return p
}

private func infoEventPayload(_ event: String, _ i: ViewerInfo) -> [String: Any] {
    [
        "event": event,
        "host_name": i.hostName,
        "host_os": Int(i.hostOS),
        "display_id": Int(i.displayId),
        "displays": i.displays.map { ["id": Int($0.id), "name": $0.name, "width": $0.width, "height": $0.height, "main": $0.main] },
        "width": i.width,
        "height": i.height,
        "fps": i.fps,
        "kbps": i.kbps,
        "hevc": i.hevc,
    ]
}

private func resolveViewer(_ id: UInt64) -> ViewerController? {
    if id != 0 { return viewerSlots[id]?.controller }
    let all = viewerSlots.values.compactMap { $0.controller }
    return all.first { $0.window.isKeyWindow } ?? all.first { $0.window.isMainWindow } ?? all.first
}

/// Connects (in the background) and opens a viewer window. Params JSON: host, port, password,
/// width, height, fps, kbps, hevc, audio, clipboard, display_id, cursor_in_video, swap_ctrl_cmd,
/// show_stats, fullscreen, show_toolbar, edge_pos. Events: connected, reconnected,
/// reconnect_failed, cmd, edge_pos, window_state, then exactly one closed. Any thread.
@_cdecl("ls_viewer_open")
public func ls_viewer_open(_ json: UnsafePointer<CChar>, _ cb: LSEventCallback, _ ctx: UnsafeMutableRawPointer?) -> UInt64 {
    viewerIdLock.lock()
    let id = nextViewer
    nextViewer += 1
    viewerIdLock.unlock()

    let text = String(cString: json)
    let slot = ViewerSlot(cb: cb, ctx: ctx)
    guard let obj = (try? JSONSerialization.jsonObject(with: Data(text.utf8))) as? [String: Any],
          let p = parseViewerParams(obj)
    else {
        slot.finish("参数错误", swap: nil, stats: nil)
        return id
    }
    func bool(_ k: String, _ d: Bool) -> Bool { (obj[k] as? NSNumber)?.boolValue ?? d }
    let swap = bool("swap_ctrl_cmd", true)
    let stats = bool("show_stats", false)
    let fullscreen = bool("fullscreen", false)
    let showToolbar = bool("show_toolbar", true)
    let edgePos = CGFloat((obj["edge_pos"] as? NSNumber)?.doubleValue ?? 0.5)

    onMain { viewerSlots[id] = slot }
    DispatchQueue.global(qos: .userInitiated).async {
        let session: ViewerSession
        do {
            session = try ViewerSession.connect(p)
        } catch {
            log("viewer: connect \(p.host):\(p.port) failed: \(error)")
            onMain {
                viewerSlots[id] = nil
                slot.finish("\(error)", swap: nil, stats: nil)
            }
            return
        }
        onMain {
            if slot.cancelled {
                session.close()
                viewerSlots[id] = nil
                slot.finish(nil, swap: nil, stats: nil)
                return
            }
            let i = session.info
            let c = ViewerController(session: session, swapPref: swap, showStats: stats, fullscreen: fullscreen,
                                     showToolbar: showToolbar, edgePos: edgePos)
            // Register controller BEFORE emitting "connected" so immediate ls_viewer_set_ui finds it.
            slot.controller = c
            c.onCommand = { cmdId in
                slot.emitEvent(["event": "cmd", "id": Int(cmdId)])
            }
            c.onEdgePos = { pos in
                slot.emitEvent(["event": "edge_pos", "pos": Double(pos)])
            }
            c.onWindowState = { fs, game in
                slot.emitEvent(["event": "window_state", "fullscreen": fs, "game": game])
            }
            c.onReconnected = { newInfo in
                slot.emitEvent(infoEventPayload("reconnected", newInfo))
            }
            c.onReconnectFailed = { err, restored in
                slot.emitEvent(["event": "reconnect_failed", "error": err, "restored": restored])
            }
            c.onClosed = { [weak c] reason in
                viewerSlots[id] = nil
                // The swap only applies to Windows hosts: don't let a Mac session overwrite it.
                let windowsHost = (c?.session.info.hostOS ?? i.hostOS) == P.osWindows
                slot.finish(reason, swap: windowsHost ? c?.swapCmdCtrl : nil, stats: c?.showStats,
                            edgePos: c?.edgePos, fullscreen: c?.isFullscreen)
                slot.controller = nil
            }
            slot.emitEvent(infoEventPayload("connected", i))
            c.show()
        }
    }
    return id
}

/// Pushes session_ui::ui_json(&st) to the open viewer window (menus, toolbar, panel, toggles).
@_cdecl("ls_viewer_set_ui")
public func ls_viewer_set_ui(_ id: UInt64, _ ui_json: UnsafePointer<CChar>) {
    let text = String(cString: ui_json)
    onMain {
        resolveViewer(id)?.applyUI(json: text)
    }
}

/// Reconnects an open viewer window in place with new stream params (rolling back on failure).
@_cdecl("ls_viewer_reconnect")
public func ls_viewer_reconnect(_ id: UInt64, _ params_json: UnsafePointer<CChar>) {
    let text = String(cString: params_json)
    onMain {
        guard let v = resolveViewer(id),
              let obj = (try? JSONSerialization.jsonObject(with: Data(text.utf8))) as? [String: Any],
              let p = parseViewerParams(obj)
        else { return }
        v.reconnect(to: p)
    }
}

/// Shows a centered click-through translucent toast inside the viewer window.
@_cdecl("ls_viewer_toast")
public func ls_viewer_toast(_ id: UInt64, _ text: UnsafePointer<CChar>) {
    let s = String(cString: text)
    onMain {
        resolveViewer(id)?.showToast(s)
    }
}

/// Sends a JSON array of Set-1 scancodes (press in order, release in reverse), bypassing swapCmdCtrl.
@_cdecl("ls_viewer_send_combo")
public func ls_viewer_send_combo(_ id: UInt64, _ scancodes_json: UnsafePointer<CChar>) {
    let text = String(cString: scancodes_json)
    onMain {
        guard let v = resolveViewer(id),
              let arr = (try? JSONSerialization.jsonObject(with: Data(text.utf8))) as? [NSNumber]
        else { return }
        v.sendCombo(arr.map { $0.uint16Value })
    }
}

/// Ends the session and closes its window (or cancels the connection attempt).
@_cdecl("ls_viewer_close")
public func ls_viewer_close(_ id: UInt64) {
    onMain {
        guard let slot = viewerSlots[id] else { return }
        if let c = slot.controller { c.close() } else { slot.cancelled = true }
    }
}

/// Sends a viewer command for the given id, or for the frontmost viewer when id is 0.
@_cdecl("ls_viewer_command")
public func ls_viewer_command(_ id: UInt64, _ cmd: UnsafePointer<CChar>) {
    let c = String(cString: cmd)
    onMain {
        guard let v = resolveViewer(id) else { return }
        switch c {
        case "fullscreen": v.toggleFullScreen()
        case "minimize": v.minimize()
        case "refresh": v.refresh()
        case "close": v.close()
        case "menu_full": v.openFullMenu()
        case "game_on": v.setGameMode(true)
        case "game_off": v.setGameMode(false)
        case "game": v.setGameMode(!v.gameMode)
        case "clipboard_on": v.setClipboardEnabled(true)
        case "clipboard_off": v.setClipboardEnabled(false)
        case "stats_on": v.showStats = true
        case "stats_off": v.showStats = false
        case "stats": v.showStats.toggle()
        case "swap_on": v.swapCmdCtrl = true
        case "swap_off": v.swapCmdCtrl = false
        case "swap": v.swapCmdCtrl.toggle()
        case "toolbar_on": v.showToolbar = true
        case "toolbar_off": v.showToolbar = false
        case "toolbar": v.showToolbar.toggle()
        default: log("viewer: unknown command \(c)")
        }
    }
}

/// {"swap_ctrl_cmd":bool,"show_stats":bool} of the frontmost viewer, or "null" when none.
@_cdecl("ls_viewer_state")
public func ls_viewer_state() -> UnsafeMutablePointer<CChar>? {
    let read = { () -> String in
        guard let v = resolveViewer(0) else { return "null" }
        return "{\"swap_ctrl_cmd\":\(v.swapCmdCtrl),\"show_stats\":\(v.showStats)}"
    }
    return cString(Thread.isMainThread ? read() : DispatchQueue.main.sync(execute: read))
}
