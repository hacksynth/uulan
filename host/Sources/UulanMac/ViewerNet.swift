import Darwin
import Foundation

// Viewer side of protocol v2: this Mac controls another uulan host (Mac or Windows).
// Mirrors client/src/net.rs: TCP control, UDP video reassembly with NACK, ping, audio.

/// A display the remote host offers (HelloAck / discovery).
struct RemoteDisplay {
    let id: UInt32
    let width: Int
    let height: Int
    let main: Bool
    let name: String

    /// u8 count, then per display: u32 id, u16 w, u16 h, u8 main, str8 name.
    static func readList(_ r: inout Reader) -> [RemoteDisplay]? {
        guard let n = r.u8() else { return nil }
        var out: [RemoteDisplay] = []
        for _ in 0..<n {
            guard let id = r.u32(), let w = r.u16(), let h = r.u16(), let m = r.u8(), let name = r.str8() else { return nil }
            out.append(RemoteDisplay(id: id, width: Int(w), height: Int(h), main: m != 0, name: name))
        }
        return out
    }
}

extension Reader {
    mutating func str8() -> String? {
        guard let n = u8(), let b = bytes(Int(n)) else { return nil }
        return String(decoding: b, as: UTF8.self)
    }

    mutating func rest() -> [UInt8] {
        defer { pos = b.count }
        return pos < b.count ? Array(b[pos...]) : []
    }
}

struct ViewerParams {
    var host: String
    var port: UInt16 = 47800
    var password: String
    /// 0 = the display's native size (the window's viewport limits it afterwards).
    var width = 0
    var height = 0
    var fps = 60
    var kbps = 50_000
    var hevc = false
    var audio = true
    var clipboard = true
    /// 0 = the host's main display.
    var displayId: UInt32 = 0
    /// Ask the host to draw its pointer into the video (no local cursor).
    var cursorInVideo = false
    /// The window's video area in physical pixels on an in-place reconnect: sent after the
    /// password, so the host starts the stream at that size (hosts that don't know it ignore it).
    var viewport: (width: Int, height: Int)? = nil
}

struct ViewerInfo {
    var token: UInt32 = 0
    var udpPort: UInt16 = 0
    var width = 0
    var height = 0
    var fps = 0
    var kbps = 0
    var hevc = false
    var audio = false
    var clipboard = false
    /// The host takes loss / RTT reports (U_TELEMETRY) and adapts the bitrate to them.
    var telemetry = false
    var displayId: UInt32 = 0
    var displays: [RemoteDisplay] = []
    var hostName = ""
    var hostOS: UInt8 = P.osMac

    var osName: String { hostOS == P.osWindows ? "Windows" : "Mac" }
}

struct VideoFrame {
    let id: UInt32
    let key: Bool
    let data: [UInt8]
}

enum ViewerEvent {
    case cursorShape(id: UInt32, hotX: Int, hotY: Int, w: Int, h: Int, bgra: [UInt8])
    case cursorSet(UInt32)
    case clipboard(String)
    /// The stream changed size; frames from `first` on are encoded at w×h.
    case streamSize(w: Int, h: Int, first: UInt32)
    /// The session is over (host closed it, network error). Sent once, not after close().
    case closed(String)
}

struct ViewerError: Error, CustomStringConvertible {
    let description: String
    init(_ s: String) { description = s }
}

/// Counters for the stats overlay. Read with `ViewerSession.stats()`.
struct ViewerStats {
    var frames = 0
    var bytes = 0
    var dropped = 0
    var nacks = 0
    var keyframeRequests = 0
    var rttUs: UInt64 = 0
    var audioPackets = 0
}

@inline(__always) private func since(_ t: UInt64, _ now: UInt64) -> UInt64 { now >= t ? now - t : 0 }

/// One frame being reassembled. `count == 0` = known to exist (a later frame or the heartbeat
/// said so) but no fragment seen yet.
private final class Asm {
    var count = 0
    var got = 0
    var have: [Bool] = []
    var data: [UInt8] = []
    var lastLen = 0
    var key = false
    let firstSeen: UInt64
    /// The fields below are on the link-alive clock (see ViewerSession.aliveNow).
    let firstAlive: UInt64
    var lastNack: UInt64 = 0
    var nacks = 0
    /// One past the highest fragment index seen; `prevHi` is its value at the previous tick, so
    /// a hole below it is a loss rather than a packet still on the wire.
    var hi = 0
    var prevHi = 0
    var lastRxAlive: UInt64 = 0
    var nackedAt: [UInt64] = []
    /// Telemetry: fragments already counted as lost in transmission (NACKed or given up), and
    /// whether the whole frame was NACKed before its size was known.
    var counted: [Bool] = []
    var wholeMissed = false

    init(now: UInt64, alive: UInt64) {
        firstSeen = now
        firstAlive = alive
    }

    func setup(count n: Int) {
        count = n
        have = [Bool](repeating: false, count: n)
        nackedAt = [UInt64](repeating: 0, count: n)
        counted = [Bool](repeating: wholeMissed, count: n)
        data = [UInt8](repeating: 0, count: n * P.maxPayload)
    }

    var complete: Bool { count > 0 && got == count }
    var big: Bool { count > P.bigFramePkts }
}

final class ViewerSession {
    let params: ViewerParams
    let info: ViewerInfo

    /// Video access units in decode order, starting at a keyframe (UDP thread).
    var onFrame: ((VideoFrame) -> Void)?
    /// s16 interleaved PCM (UDP thread).
    var onAudio: ((_ seq: UInt32, _ rate: Int, _ channels: Int, _ pcm: UnsafeRawBufferPointer) -> Void)?
    /// Control events (TCP thread).
    var onEvent: ((ViewerEvent) -> Void)?

    private let tcp: Int32
    private let udp: Int32
    private var hostUdp: sockaddr_in
    private let hostIP: UInt32
    private let txQueue = DispatchQueue(label: "uulan.viewer.tcp-tx", qos: .userInteractive)

    private let lock = NSLock()
    private var started = false
    private var stopped = false
    private var tcpOpen = true      // txQueue only
    private var udpOpen = true      // under `lock`
    private var mouseSeq: UInt32 = 0
    private var awdl: AwdlGuard.Hold?   // set in start(), released when the TCP loop ends
    private var lastKeyframeReq: UInt64 = 0
    private var counters = ViewerStats()

    // UDP receive state (udp-rx thread only).
    private var frames: [UInt32: Asm] = [:]
    private var next: UInt32?
    private var maxSeen: UInt32 = 0
    private var waitingKey = false
    private var firstVideoUs: UInt64 = 0
    private var firstActivityUs: UInt64 = 0
    private var lastHello: UInt64 = 0
    private var lastPing: UInt64 = 0
    private var lastTick: UInt64 = 0
    private var lastDelivered: UInt32 = 0
    private var rttUs: UInt64 = 0
    /// Link-alive clock: follows the wall clock while packets keep arriving, but a silence adds at
    /// most `aliveGapUs`. A Mac's Wi-Fi radio leaves the AP's channel for ~90 ms every ~0.5 s
    /// (AWDL); nothing can arrive then and our own NACKs wait in the radio's queue. NACK retries
    /// and give-up timers run on this clock, so a stall doesn't turn into duplicate NACKs and
    /// dropped frames (and keyframe requests) — they resume when the link does.
    private var lastRxUs: UInt64 = 0
    private var aliveAtRx: UInt64 = 0
    private static let aliveGapUs: UInt64 = 2000
    /// NACK -> repair delay (link-alive µs), following its recent peak. After a stall the AP
    /// sends its backlog first, so repairs take several RTTs: retrying sooner only duplicates them.
    private var repairUs: UInt64 = 0

    // Telemetry (U_TELEMETRY, schema 2) for the host's rate control.
    private var lastTelemetry: UInt64 = 0
    private var telemSeq: UInt32 = 0
    private var rttSamples: [UInt64] = []
    private var pktsExpected: UInt32 = 0
    private var pktsMissing: UInt32 = 0
    private var pktsExpectedBig: UInt32 = 0
    private var pktsMissingBig: UInt32 = 0

    private func noteRepair(_ d: UInt64) {
        let d = min(d, 100_000)
        // Peak-hold with a slow decay: one quick repair must not undo a slow one.
        repairUs = max(d, repairUs - repairUs / 16)
    }

    private func countMissing(_ a: Asm, _ i: Int) {
        guard !a.counted[i] else { return }
        a.counted[i] = true
        pktsMissing &+= 1
        if a.big { pktsMissingBig &+= 1 }
    }

    /// A frame given up or evicted: its fragments that never came were lost too.
    private func countRemaining(_ a: Asm) {
        guard a.count > 0 else { return }
        for i in 0..<a.count where !a.have[i] { countMissing(a, i) }
    }

    private func aliveNow(_ now: UInt64) -> UInt64 {
        lastRxUs == 0 ? now : aliveAtRx &+ min(since(lastRxUs, now), Self.aliveGapUs)
    }

    private init(params: ViewerParams, info: ViewerInfo, tcp: Int32, udp: Int32, hostUdp: sockaddr_in) {
        self.params = params
        self.info = info
        self.tcp = tcp
        self.udp = udp
        self.hostUdp = hostUdp
        self.hostIP = hostUdp.sin_addr.s_addr
    }

    // MARK: connect

    /// Blocking: TCP connect + Hello/HelloAck + UDP socket. Call `start()` after setting the callbacks.
    static func connect(_ p: ViewerParams) throws -> ViewerSession {
        let addr = try resolve(p.host, port: p.port)
        let fd = socket(AF_INET, SOCK_STREAM, 0)
        guard fd >= 0 else { throw ViewerError("socket: errno \(errno)") }
        var ok = false
        defer { if !ok { Darwin.close(fd) } }
        try connectWithTimeout(fd, addr, seconds: 5, label: "\(p.host):\(p.port)")
        var one: Int32 = 1
        setsockopt(fd, IPPROTO_TCP, TCP_NODELAY, &one, socklen_t(MemoryLayout<Int32>.size))
        setsockopt(fd, SOL_SOCKET, SO_NOSIGPIPE, &one, socklen_t(MemoryLayout<Int32>.size))

        let pw = Array(p.password.utf8)
        var flags: UInt8 = 0
        if p.audio { flags |= P.flagAudio }
        if p.clipboard { flags |= P.flagClipboard }
        if p.cursorInVideo { flags |= P.flagCursorInVideo }
        flags |= P.flagTelemetry
        var w = Writer()
        w.u16(P.version)
        w.u16(UInt16(clamping: p.width)); w.u16(UInt16(clamping: p.height))
        w.u16(UInt16(clamping: p.fps)); w.u32(UInt32(clamping: p.kbps))
        w.u8(p.hevc ? 1 : 0); w.u8(flags)
        w.u32(p.displayId)
        w.u16(UInt16(clamping: pw.count)); w.raw(pw)
        if let v = p.viewport, v.width > 0, v.height > 0 {
            w.u16(UInt16(clamping: v.width)); w.u16(UInt16(clamping: v.height))
        }
        guard sendAll(fd, frame(P.hello, w.bytes)) else { throw ViewerError("发送 Hello 失败") }

        setTimeout(fd, seconds: 15)
        guard let (ty, body) = readMsg(fd) else { throw ViewerError("等待被控端回应超时或连接被关闭") }
        setTimeout(fd, seconds: 0)
        guard ty == P.helloAck, let status = body.first else { throw ViewerError("被控端回应异常 (type \(ty))") }
        switch status {
        case 0: break
        case 1: throw ViewerError("密码错误")
        case 2: throw ViewerError("版本不匹配：请把两端更新到同一版本")
        default: throw ViewerError("被控端无法开始采集/编码（Mac 被控端请检查屏幕录制权限）")
        }
        var r = Reader(body, pos: 1)
        var info = ViewerInfo()
        guard let token = r.u32(), let udpPort = r.u16(), let width = r.u16(), let height = r.u16(),
              let fps = r.u16(), let kbps = r.u32(), let hevc = r.u8(), let granted = r.u8(),
              let displayId = r.u32(), let displays = RemoteDisplay.readList(&r), let name = r.str8()
        else { throw ViewerError("HelloAck 太短") }
        info.token = token
        info.udpPort = udpPort
        info.width = Int(width)
        info.height = Int(height)
        info.fps = Int(fps)
        info.kbps = Int(kbps)
        info.hevc = hevc == 1
        info.audio = granted & P.flagAudio != 0
        info.clipboard = granted & P.flagClipboard != 0
        info.telemetry = granted & P.flagTelemetry != 0
        info.displayId = displayId
        info.displays = displays
        info.hostName = name
        info.hostOS = r.u8() ?? P.osMac

        let u = socket(AF_INET, SOCK_DGRAM, 0)
        guard u >= 0 else { throw ViewerError("UDP socket: errno \(errno)") }
        // Big enough for a 4K keyframe burst; macOS caps it at kern.ipc.maxsockbuf.
        for mb in [8, 6, 4, 2] {
            var size = Int32(mb << 20)
            if setsockopt(u, SOL_SOCKET, SO_RCVBUF, &size, socklen_t(MemoryLayout<Int32>.size)) == 0 { break }
        }
        var snd = Int32(1 << 20)
        setsockopt(u, SOL_SOCKET, SO_SNDBUF, &snd, socklen_t(MemoryLayout<Int32>.size))
        var tos = Int32(0xB8)
        setsockopt(u, IPPROTO_IP, IP_TOS, &tos, socklen_t(MemoryLayout<Int32>.size))
        var local = sockaddr_in()
        local.sin_len = UInt8(MemoryLayout<sockaddr_in>.size)
        local.sin_family = sa_family_t(AF_INET)
        local.sin_addr.s_addr = INADDR_ANY
        let br = withUnsafePointer(to: &local) {
            $0.withMemoryRebound(to: sockaddr.self, capacity: 1) { bind(u, $0, socklen_t(MemoryLayout<sockaddr_in>.size)) }
        }
        guard br == 0 else { Darwin.close(u); throw ViewerError("UDP bind: errno \(errno)") }
        var tv = timeval(tv_sec: 0, tv_usec: 2000)
        setsockopt(u, SOL_SOCKET, SO_RCVTIMEO, &tv, socklen_t(MemoryLayout<timeval>.size))

        var hostUdp = addr
        hostUdp.sin_port = info.udpPort.bigEndian
        ok = true
        return ViewerSession(params: p, info: info, tcp: fd, udp: u, hostUdp: hostUdp)
    }

    func start() {
        lock.lock()
        if stopped || started {
            lock.unlock()
            return
        }
        started = true
        lock.unlock()
        awdl = AwdlGuard.shared.hold(fd: tcp, label: "connection to \(params.host)")
        let t = Thread { [self] in tcpLoop() }
        t.name = "uulan.viewer.tcp-rx"
        t.qualityOfService = .userInteractive
        t.start()
        let u = Thread { [self] in udpLoop() }
        u.name = "uulan.viewer.udp-rx"
        u.qualityOfService = .userInteractive
        u.start()
    }

    /// Ends the session: the host sees the TCP connection close at once. No `.closed` event follows.
    func close() {
        lock.lock()
        let was = stopped
        let wasStarted = started
        stopped = true
        if !was && !wasStarted {
            udpOpen = false
        }
        lock.unlock()
        guard !was else { return }
        if wasStarted {
            shutdown(tcp, SHUT_RDWR)
        } else {
            // Cancelled before start(): loops will never run, so close both sockets directly.
            Darwin.close(tcp)
            Darwin.close(udp)
        }
    }

    private var isStopped: Bool {
        lock.lock(); defer { lock.unlock() }
        return stopped
    }

    func stats() -> ViewerStats {
        lock.lock(); defer { lock.unlock() }
        return counters
    }

    private func bump(_ f: (inout ViewerStats) -> Void) {
        lock.lock(); f(&counters); lock.unlock()
    }

    // MARK: input (any thread)

    private func tcpSend(_ type: UInt8, _ payload: [UInt8]) {
        let msg = Self.frame(type, payload)
        txQueue.async { [self] in
            guard tcpOpen else { return }
            if !Self.sendAll(tcp, msg) { tcpOpen = false }
        }
    }

    /// `sc`: PC Set-1 scancode (0xE0xx = extended).
    func key(_ sc: UInt16, down: Bool, isRepeat: Bool = false) {
        var w = Writer(capacity: 3)
        w.u16(sc); w.u8((down ? 1 : 0) | (isRepeat ? 2 : 0))
        tcpSend(P.key, w.bytes)
    }

    /// 0..65535 over the stream.
    func mouseMove(_ x: UInt16, _ y: UInt16) {
        lock.lock(); defer { lock.unlock() }
        guard udpOpen else { return }
        mouseSeq &+= 1
        var w = Writer(capacity: 16)
        w.udpHeader(type: P.mouseMove, flags: 0, token: info.token)
        w.u32(mouseSeq); w.u16(x); w.u16(y)
        sendUdpLocked(w.bytes)
    }

    /// Game mode: relative mouse delta (UDP 0x17).
    func mouseRelative(dx: Int16, dy: Int16) {
        lock.lock(); defer { lock.unlock() }
        guard udpOpen else { return }
        mouseSeq &+= 1
        var w = Writer(capacity: 16)
        w.udpHeader(type: P.mouseRelative, flags: 0, token: info.token)
        w.u32(mouseSeq); w.i16(dx); w.i16(dy)
        sendUdpLocked(w.bytes)
    }

    /// 0 left, 1 right, 2 middle, 3 back, 4 forward. `atCurrent`: game mode (click at current pointer).
    func mouseButton(_ b: UInt8, down: Bool, _ x: UInt16, _ y: UInt16, atCurrent: Bool = false) {
        var w = Writer(capacity: 6)
        w.u8(b); w.u8((down ? 1 : 0) | (atCurrent ? 2 : 0)); w.u16(x); w.u16(y)
        tcpSend(P.mouseButton, w.bytes)
    }

    /// 1/120 notch units; dy > 0 scrolls up, dx > 0 scrolls right.
    func scroll(dx: Int16, dy: Int16) {
        var w = Writer(capacity: 4)
        w.i16(dx); w.i16(dy)
        tcpSend(P.scroll, w.bytes)
    }

    func releaseAll() { tcpSend(P.releaseAll, []) }

    func clipboard(_ text: String) {
        var w = Writer(capacity: text.utf8.count + 1)
        w.u8(0); w.raw(text.utf8)
        if w.bytes.count < P.maxMessage - 16 { tcpSend(P.clipboard, w.bytes) }
    }

    /// The window's video area in physical pixels.
    func viewport(_ width: Int, _ height: Int) {
        var w = Writer(capacity: 4)
        w.u16(UInt16(clamping: width)); w.u16(UInt16(clamping: height))
        tcpSend(P.viewport, w.bytes)
    }

    func visibility(_ visible: Bool) { tcpSend(P.visibility, [visible ? 1 : 0]) }

    func requestKeyframe() {
        lock.lock(); lastKeyframeReq = Clock.nowUs(); counters.keyframeRequests += 1; lock.unlock()
        tcpSend(P.requestKeyframe, [])
    }

    /// At most one request per 200 ms, shared by reassembly and the decoder.
    func requestKeyframeThrottled() {
        let now = Clock.nowUs()
        lock.lock()
        if lastKeyframeReq != 0 && since(lastKeyframeReq, now) < 200_000 { lock.unlock(); return }
        lastKeyframeReq = now
        counters.keyframeRequests += 1
        lock.unlock()
        tcpSend(P.requestKeyframe, [])
    }

    // MARK: TCP receive

    private func tcpLoop() {
        var reason = "连接已断开"
        while true {
            guard let (ty, body) = Self.readMsg(tcp) else { break }
            var r = Reader(body)
            switch ty {
            case P.cursorShape:
                guard let id = r.u32(), let hx = r.u16(), let hy = r.u16(), let w = r.u16(), let h = r.u16(),
                      let px = r.bytes(Int(w) * Int(h) * 4) else { continue }
                onEvent?(.cursorShape(id: id, hotX: Int(hx), hotY: Int(hy), w: Int(w), h: Int(h), bgra: px))
            case P.cursorSet:
                if let id = r.u32() { onEvent?(.cursorSet(id)) }
            case P.clipboard:
                guard r.u8() == 0 else { continue }
                onEvent?(.clipboard(String(decoding: r.rest(), as: UTF8.self)))
            case P.streamSize:
                if let w = r.u16(), let h = r.u16(), let first = r.u32() {
                    onEvent?(.streamSize(w: Int(w), h: Int(h), first: first))
                }
            case P.bye:
                switch r.u8() {
                case P.byeReplaced: reason = "另一个控制端连上了这台电脑，本连接已被取代"
                case P.byeClosedOnHost: reason = "被控端断开了连接"
                default: reason = "被控端结束了会话"
                }
            default:
                break   // StreamTargets etc.: nothing to do here
            }
        }
        lock.lock()
        let wasStopped = stopped
        stopped = true
        lock.unlock()
        txQueue.async { [self] in
            tcpOpen = false
            Darwin.close(tcp)
        }
        awdl?.release()
        if !wasStopped { onEvent?(.closed(reason)) }
    }

    // MARK: UDP receive

    private func sendUdpLocked(_ pkt: [UInt8]) {
        var a = hostUdp
        _ = pkt.withUnsafeBytes { bp in
            withUnsafePointer(to: &a) {
                $0.withMemoryRebound(to: sockaddr.self, capacity: 1) {
                    sendto(udp, bp.baseAddress, bp.count, 0, $0, socklen_t(MemoryLayout<sockaddr_in>.size))
                }
            }
        }
    }

    private func sendUdp(_ pkt: [UInt8]) {
        lock.lock(); defer { lock.unlock() }
        if udpOpen { sendUdpLocked(pkt) }
    }

    private func sendHello(_ now: UInt64) {
        lastHello = now
        var w = Writer(capacity: 12)
        w.udpHeader(type: P.udpHello, flags: 0, token: info.token)
        w.u32(lastDelivered)
        sendUdp(w.bytes)
    }

    private func sendPing(_ now: UInt64) {
        lastPing = now
        var w = Writer(capacity: 16)
        w.udpHeader(type: P.ping, flags: 0, token: info.token)
        w.u64(now)
        sendUdp(w.bytes)
    }

    /// Same layout as the Rust viewer (crates/core/src/net.rs send_telemetry), schema 2. Timing
    /// fields this viewer doesn't measure are 0; the host reads RTT, loss and the counters.
    private func sendTelemetry(_ now: UInt64) {
        let interval = UInt16(clamping: since(lastTelemetry, now) / 1000)
        lastTelemetry = now
        telemSeq &+= 1
        var rttMin: UInt64 = 0, rttP95: UInt64 = 0
        if !rttSamples.isEmpty {
            rttSamples.sort()
            rttMin = rttSamples[0]
            rttP95 = rttSamples[min(rttSamples.count - 1, rttSamples.count * 95 / 100)]
            rttSamples.removeAll(keepingCapacity: true)
        }
        lock.lock()
        let c = counters
        lock.unlock()
        var w = Writer(capacity: P.udpHeader + 112)
        w.udpHeader(type: P.telemetry, flags: 0, token: info.token)
        w.u8(P.telemetrySchema); w.u8(0); w.u16(interval)
        w.u32(telemSeq); w.u32(lastDelivered)
        w.u32(UInt32(clamping: rttMin)); w.u32(UInt32(clamping: rttP95))
        for _ in 0..<12 { w.u32(0) }   // cap->rx, reassembly, queue, decode, present, e2e (avg, p95)
        w.u32(UInt32(truncatingIfNeeded: c.frames))
        w.u32(UInt32(truncatingIfNeeded: c.frames))   // rendered: not tracked here
        w.u32(UInt32(truncatingIfNeeded: c.dropped))
        w.u32(0)                                       // decode drops
        w.u32(UInt32(truncatingIfNeeded: c.nacks))
        w.u32(UInt32(truncatingIfNeeded: c.keyframeRequests))
        w.u32(pktsExpected); w.u32(pktsMissing)
        w.u16(0); w.u16(0)                             // decoder queue depths
        w.u32(pktsExpectedBig); w.u32(pktsMissingBig)
        sendUdp(w.bytes)
    }

    private func udpLoop() {
        let start = Clock.nowUs()
        sendHello(start)
        sendPing(start)
        lastTick = start
        var buf = [UInt8](repeating: 0, count: 2048)
        while !isStopped {
            var from = sockaddr_in()
            var len = socklen_t(MemoryLayout<sockaddr_in>.size)
            let n = buf.withUnsafeMutableBytes { bp in
                withUnsafeMutablePointer(to: &from) { fp in
                    fp.withMemoryRebound(to: sockaddr.self, capacity: 1) { recvfrom(udp, bp.baseAddress, bp.count, 0, $0, &len) }
                }
            }
            if n >= P.udpHeader && from.sin_addr.s_addr == hostIP {
                buf.withUnsafeBytes { handle(UnsafeRawBufferPointer(rebasing: $0[0..<n])) }
            }
            let now = Clock.nowUs()
            if since(lastTick, now) >= 1000 {
                lastTick = now
                tick(now)
            }
        }
        lock.lock()
        udpOpen = false
        Darwin.close(udp)
        lock.unlock()
    }

    private func handle(_ p: UnsafeRawBufferPointer) {
        let magic = p.loadUnaligned(fromByteOffset: 0, as: UInt16.self).littleEndian
        let type = p[2]
        let flags = p[3]
        let token = p.loadUnaligned(fromByteOffset: 4, as: UInt32.self).littleEndian
        guard magic == P.magic, token == info.token else { return }
        let rxNow = Clock.nowUs()
        aliveAtRx = aliveNow(rxNow)
        lastRxUs = rxNow
        let body = UnsafeRawBufferPointer(rebasing: p[P.udpHeader...])
        switch type {
        case P.video:
            guard body.count >= 16 else { return }
            let fid = body.loadUnaligned(fromByteOffset: 0, as: UInt32.self).littleEndian
            let idx = Int(body.loadUnaligned(fromByteOffset: 4, as: UInt16.self).littleEndian)
            let cnt = Int(body.loadUnaligned(fromByteOffset: 6, as: UInt16.self).littleEndian)
            onVideo(fid, idx, cnt, flags & 1 != 0, UnsafeRawBufferPointer(rebasing: body[16...]))
        case P.pong:
            guard body.count >= 16 else { return }
            let c1 = body.loadUnaligned(fromByteOffset: 0, as: UInt64.self).littleEndian
            let h2 = body.loadUnaligned(fromByteOffset: 8, as: UInt64.self).littleEndian
            let c4 = Clock.nowUs()
            var rtt = since(c1, c4)
            if body.count >= 24 {
                let h3 = body.loadUnaligned(fromByteOffset: 16, as: UInt64.self).littleEndian
                rtt = since(since(h2, h3), rtt)
            }
            // Keep the smallest of recent samples so one late pong doesn't stretch NACK timers.
            rttUs = rttUs == 0 ? rtt : min(rtt, (rttUs * 7 + rtt) / 8 + 200)
            if rttSamples.count < 256 { rttSamples.append(rtt) }
            bump { $0.rttUs = rtt }
        case P.audio:
            guard body.count >= 19 else { return }
            let seq = body.loadUnaligned(fromByteOffset: 0, as: UInt32.self).littleEndian
            let rate = Int(body.loadUnaligned(fromByteOffset: 12, as: UInt32.self).littleEndian)
            let ch = Int(body[16])
            let frames = Int(body.loadUnaligned(fromByteOffset: 17, as: UInt16.self).littleEndian)
            let pcm = UnsafeRawBufferPointer(rebasing: body[19...])
            guard ch > 0, pcm.count == frames * ch * 2 else { return }
            bump { $0.audioPackets += 1 }
            onAudio?(seq, rate, ch, pcm)
        case P.heartbeat:
            guard body.count >= 4 else { return }
            let last = body.loadUnaligned(fromByteOffset: 0, as: UInt32.self).littleEndian
            if last > 0 && firstActivityUs == 0 { firstActivityUs = Clock.nowUs() }
            maxSeen = max(maxSeen, last)
        default:
            break
        }
    }

    private func onVideo(_ fid: UInt32, _ idx: Int, _ cnt: Int, _ key: Bool, _ payload: UnsafeRawBufferPointer) {
        guard cnt > 0, idx < cnt, payload.count <= P.maxPayload else { return }
        if let n = next, fid < n { return }   // delivered or given up
        let now = Clock.nowUs()
        if firstVideoUs == 0 { firstVideoUs = now }
        if firstActivityUs == 0 { firstActivityUs = now }
        maxSeen = max(maxSeen, fid)
        let a: Asm
        let alive = aliveNow(now)
        if let x = frames[fid] { a = x } else { a = Asm(now: now, alive: alive); frames[fid] = a }
        if a.count == 0 {
            a.setup(count: cnt)
            pktsExpected &+= UInt32(cnt)
            if a.big { pktsExpectedBig &+= UInt32(cnt) }
            if a.wholeMissed {
                pktsMissing &+= UInt32(cnt)
                if a.big { pktsMissingBig &+= UInt32(cnt) }
            }
            // First fragment of a frame we NACKed whole: a repair-delay sample.
            if a.lastNack != 0 { noteRepair(since(a.lastNack, alive)) }
        }
        guard a.count == cnt, !a.have[idx] else { return }
        if a.nackedAt[idx] != 0 { noteRepair(since(a.nackedAt[idx], alive)) }
        a.have[idx] = true
        a.got += 1
        a.hi = max(a.hi, idx + 1)
        a.lastRxAlive = alive
        a.key = key
        let off = idx * P.maxPayload
        a.data.withUnsafeMutableBytes { dst in
            if let base = dst.baseAddress, let src = payload.baseAddress, payload.count > 0 {
                (base + off).copyMemory(from: src, byteCount: payload.count)
            }
        }
        if idx == cnt - 1 { a.lastLen = payload.count }
        bump { $0.bytes += payload.count }
        if a.complete { tryDeliver(now) }
    }

    private func dropBefore(_ id: UInt32) {
        for k in frames.keys where k < id { frames[k] = nil }
    }

    private func newestCompleteKey(after: UInt32? = nil) -> UInt32? {
        var best: UInt32?
        for (id, a) in frames where a.complete && a.key && (after.map { id > $0 } ?? true) {
            if best.map({ id > $0 }) ?? true { best = id }
        }
        return best
    }

    private func tryDeliver(_ now: UInt64) {
        while true {
            let n: UInt32
            if let x = next {
                n = x
            } else {
                // Start at the newest complete keyframe.
                guard let kid = newestCompleteKey() else { return }
                dropBefore(kid)
                next = kid
                n = kid
            }
            if let a = frames[n], a.complete {
                frames[n] = nil
                next = n &+ 1
                if waitingKey && !a.key {
                    bump { $0.dropped += 1 }
                    continue   // references a frame we gave up on
                }
                waitingKey = false
                deliver(n, a)
                continue
            }
            // Jump to an already-complete newer keyframe.
            if let kid = newestCompleteKey(after: n) {
                bump { $0.dropped += Int(kid &- n) }
                dropBefore(kid)
                next = kid
                waitingKey = false
                continue
            }
            break
        }
    }

    private func deliver(_ id: UInt32, _ a: Asm) {
        let len = (a.count - 1) * P.maxPayload + a.lastLen
        var data = a.data
        data.removeSubrange(len...)
        lastDelivered = id
        bump { $0.frames += 1 }
        onFrame?(VideoFrame(id: id, key: a.key, data: data))
    }

    private func tick(_ now: UInt64) {
        // With telemetry, ping often: the host judges queueing by the smallest RTT of each
        // report, which a periodic Wi-Fi stall can't raise but a standing queue does.
        if since(lastPing, now) >= (info.telemetry ? 50_000 : 200_000) { sendPing(now) }
        if info.telemetry && firstVideoUs != 0 && since(lastTelemetry, now) >= 500_000 {
            sendTelemetry(now)
        }
        let helloEvery: UInt64 = firstVideoUs == 0 ? 50_000 : 1_000_000
        if since(lastHello, now) >= helloEvery { sendHello(now) }

        if let n = next {
            // Frames we know exist (a newer one arrived / heartbeat) but saw nothing of.
            if maxSeen >= n {
                let span = min(maxSeen - n, 64)
                for k in 0...span where frames[n &+ k] == nil { frames[n &+ k] = Asm(now: now, alive: aliveNow(now)) }
            }
        } else {
            let stall = firstVideoUs != 0
                ? since(firstVideoUs, now) > 200_000
                : maxSeen > 0 && since(firstActivityUs, now) > 50_000
            if stall { requestKeyframeThrottled() }
        }

        // NACK only fragments that are really lost: a hole below a fragment seen a tick ago,
        // a later frame already started, or the frame stopped making progress while the link
        // didn't. Retries and stalls count link-alive time.
        let alive = aliveNow(now)
        let rtt = max(rttUs, 1000)
        let retry = min(max(2 * rtt, 4000, repairUs * 3 / 2), 60_000)
        let tailStall = max(2 * rtt, 3000)
        var nacks: [(UInt32, [UInt16])] = []
        for (id, a) in frames where !a.complete {
            // A newer frame has started, so this one's fragments should all be here — unless it is
            // being repaired: retransmissions are still arriving behind newer frames.
            let newer = id < maxSeen
            let overtaken = newer && a.lastNack == 0
            if a.count == 0 {
                if newer && since(a.firstSeen, now) >= 3000 && (a.lastNack == 0 || since(a.lastNack, alive) >= retry) {
                    a.lastNack = alive
                    a.nacks += 1
                    a.wholeMissed = true
                    nacks.append((id, []))
                }
                continue
            }
            let stalled = since(max(a.lastRxAlive, a.firstAlive), alive) >= tailStall
            let limit = overtaken || stalled ? a.count : a.prevHi
            a.prevHi = a.hi
            var missing: [UInt16] = []
            for i in 0..<limit where !a.have[i] {
                let t = a.nackedAt[i]
                if t != 0 && since(t, alive) < retry { continue }
                a.nackedAt[i] = alive
                countMissing(a, i)
                missing.append(UInt16(i))
                if missing.count >= 600 { break }
            }
            if !missing.isEmpty {
                a.lastNack = alive
                a.nacks += 1
                nacks.append((id, missing))
            }
        }
        for (id, missing) in nacks {
            var w = Writer(capacity: 16 + missing.count * 2)
            w.udpHeader(type: P.nack, flags: 0, token: info.token)
            w.u32(id); w.u16(UInt16(missing.count))
            for i in missing { w.u16(i) }
            sendUdp(w.bytes)
        }
        if !nacks.isEmpty { bump { $0.nacks += nacks.count } }

        // Give up on the head-of-line frame only when it stops making progress while the link
        // is alive (a radio off-channel for 90 ms is not a lost frame).
        if let n = next, let a = frames[n], !a.complete {
            let big = a.key || a.count > 80
            let base = big ? min(max(4 * rtt + 30_000, 40_000), 60_000) : min(max(3 * rtt + 15_000, 20_000), 35_000)
            // Leave room for two repair attempts when repairs are slow (after a stall).
            let timeout = max(base, 2 * retry + rtt)
            let stalled = since(max(a.lastRxAlive, a.firstAlive), alive) > timeout
            let tooOld = since(a.firstSeen, now) > 400_000
            if stalled || tooOld {
                countRemaining(a)
                frames[n] = nil
                next = n &+ 1
                waitingKey = true
                bump { $0.dropped += 1 }
                requestKeyframeThrottled()
                tryDeliver(now)
            }
        }
        if waitingKey { requestKeyframeThrottled() }
        while frames.count > 256, let oldest = frames.keys.min() {
            if let a = frames[oldest] { countRemaining(a) }
            frames[oldest] = nil
            if let n = next, oldest >= n {
                next = oldest &+ 1
                waitingKey = true
                bump { $0.dropped += 1 }
            }
        }
    }

    // MARK: socket helpers

    static func frame(_ type: UInt8, _ payload: [UInt8]) -> [UInt8] {
        var w = Writer(capacity: payload.count + 5)
        w.u32(UInt32(payload.count + 1)); w.u8(type); w.raw(payload)
        return w.bytes
    }

    static func sendAll(_ fd: Int32, _ bytes: [UInt8]) -> Bool {
        var sent = 0
        while sent < bytes.count {
            let r = bytes.withUnsafeBytes { Darwin.send(fd, $0.baseAddress! + sent, bytes.count - sent, 0) }
            if r < 0 && errno == EINTR { continue }
            if r <= 0 { return false }
            sent += r
        }
        return true
    }

    private static func readFull(_ fd: Int32, _ n: Int) -> [UInt8]? {
        var out = [UInt8](repeating: 0, count: n)
        var got = 0
        while got < n {
            let r = out.withUnsafeMutableBytes { recv(fd, $0.baseAddress! + got, n - got, 0) }
            if r < 0 && errno == EINTR { continue }
            if r <= 0 { return nil }
            got += r
        }
        return out
    }

    static func readMsg(_ fd: Int32) -> (UInt8, [UInt8])? {
        guard let lb = readFull(fd, 4) else { return nil }
        let len = Int(UInt32(lb[0]) | UInt32(lb[1]) << 8 | UInt32(lb[2]) << 16 | UInt32(lb[3]) << 24)
        guard len >= 1, len <= P.maxMessage, let body = readFull(fd, len) else { return nil }
        return (body[0], Array(body[1...]))
    }

    private static func setTimeout(_ fd: Int32, seconds: Int) {
        var tv = timeval(tv_sec: seconds, tv_usec: 0)
        setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &tv, socklen_t(MemoryLayout<timeval>.size))
    }

    /// IPv4 address of `host` (dotted quad or a name).
    static func resolve(_ host: String, port: UInt16) throws -> sockaddr_in {
        var hints = addrinfo()
        hints.ai_family = AF_INET
        hints.ai_socktype = SOCK_STREAM
        var res: UnsafeMutablePointer<addrinfo>?
        let rc = getaddrinfo(host, nil, &hints, &res)
        guard rc == 0, let first = res, let sa = first.pointee.ai_addr else {
            throw ViewerError("找不到 \(host)")
        }
        defer { freeaddrinfo(res) }
        var a = sa.withMemoryRebound(to: sockaddr_in.self, capacity: 1) { $0.pointee }
        a.sin_port = port.bigEndian
        return a
    }

    private static func connectWithTimeout(_ fd: Int32, _ addr: sockaddr_in, seconds: Int, label: String) throws {
        let fl = fcntl(fd, F_GETFL, 0)
        _ = fcntl(fd, F_SETFL, fl | O_NONBLOCK)
        var a = addr
        let r = withUnsafePointer(to: &a) {
            $0.withMemoryRebound(to: sockaddr.self, capacity: 1) { Darwin.connect(fd, $0, socklen_t(MemoryLayout<sockaddr_in>.size)) }
        }
        if r != 0 {
            guard errno == EINPROGRESS else { throw ViewerError("无法连接 \(label)：\(String(cString: strerror(errno)))") }
            var pfd = pollfd(fd: fd, events: Int16(POLLOUT), revents: 0)
            let pr = poll(&pfd, 1, Int32(seconds * 1000))
            guard pr > 0 else { throw ViewerError("连接 \(label) 超时（对方没开被控端，或被防火墙拦住）") }
            var err: Int32 = 0
            var len = socklen_t(MemoryLayout<Int32>.size)
            getsockopt(fd, SOL_SOCKET, SO_ERROR, &err, &len)
            guard err == 0 else {
                let msg = err == ECONNREFUSED ? "对方没有运行被控端" : String(cString: strerror(err))
                throw ViewerError("无法连接 \(label)：\(msg)")
            }
        }
        _ = fcntl(fd, F_SETFL, fl)
    }
}
