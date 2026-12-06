import Foundation

/// Wire constants. Keep in sync with client/src/proto.rs and PROTOCOL.md.
enum P {
    static let version: UInt16 = 2
    static let magic: UInt16 = 0x4C53
    static let maxPayload = 1376
    static let udpHeader = 8
    static let videoHeader = 24

    // TCP
    static let hello: UInt8 = 0x01
    static let helloAck: UInt8 = 0x02
    static let key: UInt8 = 0x03
    static let mouseButton: UInt8 = 0x04
    static let scroll: UInt8 = 0x05
    static let requestKeyframe: UInt8 = 0x06
    static let cursorShape: UInt8 = 0x07
    static let cursorSet: UInt8 = 0x08
    static let releaseAll: UInt8 = 0x09
    static let clipboard: UInt8 = 0x0A
    /// Host -> client before it closes a session: u8 reason (1 replaced by another viewer, 2 closed on the Mac).
    static let bye: UInt8 = 0x0B
    static let byeReplaced: UInt8 = 1
    static let byeClosedOnHost: UInt8 = 2
    /// Host -> client active target fps/bitrate update (12 B LE payload, when flagTelemetry granted).
    static let streamTargets: UInt8 = 0x0C
    static let streamTargetsSchema: UInt8 = 1
    /// Client -> host: u8 1 = window visible, 0 = minimized (drop to `hiddenFps`).
    static let visibility: UInt8 = 0x0D
    /// Client -> host: u16 w, u16 h = the window's video area in physical pixels (0,0 = no limit).
    /// The host fits the stream inside it (same aspect ratio, never above the session size).
    static let viewport: UInt8 = 0x0E
    /// Host -> client: u16 w, u16 h, u32 first frame id encoded at that size (starts with a keyframe).
    static let streamSize: UInt8 = 0x0F
    static let hiddenFps = 10
    static let reasonInit: UInt8 = 0
    static let reasonEncode: UInt8 = 1
    static let reasonDecode: UInt8 = 2
    static let reasonNetwork: UInt8 = 3
    static let reasonProbe: UInt8 = 4
    static let reasonRollback: UInt8 = 5

    // Hello flags (client -> host) / granted flags (HelloAck)
    static let flagCursorInVideo: UInt8 = 1 << 0
    static let flagAudio: UInt8 = 1 << 1
    static let flagClipboard: UInt8 = 1 << 2
    static let flagTelemetry: UInt8 = 1 << 3

    // UDP
    static let video: UInt8 = 0x10
    static let udpHello: UInt8 = 0x11
    static let mouseMove: UInt8 = 0x12
    static let nack: UInt8 = 0x13
    static let ping: UInt8 = 0x14
    static let pong: UInt8 = 0x15
    static let heartbeat: UInt8 = 0x16
    static let mouseRelative: UInt8 = 0x17
    static let audio: UInt8 = 0x18
    static let telemetry: UInt8 = 0x19
    static let telemetryPayloadLen = 104
    static let telemetrySchema: UInt8 = 2   // 1 is still accepted
    /// Frames with more fragments than this count as large in the telemetry loss split.
    static let bigFramePkts = 48

    // LAN discovery (UDP, port + 2)
    static let discoverRequest: UInt8 = 0x30
    static let discoverReply: UInt8 = 0x31

    /// HelloAck / discovery trailer: the host's OS.
    static let osMac: UInt8 = 0
    static let osWindows: UInt8 = 1
    static let osLinux: UInt8 = 2

    /// TCP message length cap.
    static let maxMessage = 1 << 20

    static let audioRate = 48_000
    static let audioChunkFrames = 240   // 5 ms
}

struct Writer {
    var bytes: [UInt8] = []

    init(capacity: Int = 64) { bytes.reserveCapacity(capacity) }

    mutating func u8(_ v: UInt8) { bytes.append(v) }
    mutating func u16(_ v: UInt16) {
        bytes.append(UInt8(truncatingIfNeeded: v))
        bytes.append(UInt8(truncatingIfNeeded: v >> 8))
    }
    mutating func i16(_ v: Int16) { u16(UInt16(bitPattern: v)) }
    mutating func u32(_ v: UInt32) {
        for i in 0..<4 { bytes.append(UInt8(truncatingIfNeeded: v >> (8 * UInt32(i)))) }
    }
    mutating func u64(_ v: UInt64) {
        for i in 0..<8 { bytes.append(UInt8(truncatingIfNeeded: v >> (8 * UInt64(i)))) }
    }
    mutating func raw<S: Sequence>(_ b: S) where S.Element == UInt8 { bytes.append(contentsOf: b) }

    /// u8 length + UTF-8 (truncated to 255 bytes on a character boundary).
    mutating func str8(_ s: String) {
        var utf8 = Array(s.utf8)
        if utf8.count > 255 {
            utf8 = Array(utf8[0..<255])
            while let last = utf8.last, last & 0xC0 == 0x80 { utf8.removeLast() }
            if let last = utf8.last, last & 0x80 != 0 { utf8.removeLast() }
        }
        u8(UInt8(utf8.count)); raw(utf8)
    }

    /// UDP common header.
    mutating func udpHeader(type: UInt8, flags: UInt8, token: UInt32) {
        u16(P.magic); u8(type); u8(flags); u32(token)
    }
}

struct Reader {
    let b: [UInt8]
    var pos: Int

    init(_ b: [UInt8], pos: Int = 0) { self.b = b; self.pos = pos }

    var remaining: Int { b.count - pos }

    mutating func u8() -> UInt8? {
        guard pos + 1 <= b.count else { return nil }
        defer { pos += 1 }
        return b[pos]
    }
    mutating func u16() -> UInt16? {
        guard pos + 2 <= b.count else { return nil }
        defer { pos += 2 }
        return UInt16(b[pos]) | UInt16(b[pos + 1]) << 8
    }
    mutating func i16() -> Int16? { u16().map { Int16(bitPattern: $0) } }
    mutating func u32() -> UInt32? {
        guard pos + 4 <= b.count else { return nil }
        var v: UInt32 = 0
        for i in 0..<4 { v |= UInt32(b[pos + i]) << (8 * UInt32(i)) }
        pos += 4
        return v
    }
    mutating func u64() -> UInt64? {
        guard pos + 8 <= b.count else { return nil }
        var v: UInt64 = 0
        for i in 0..<8 { v |= UInt64(b[pos + i]) << (8 * UInt64(i)) }
        pos += 8
        return v
    }
    mutating func bytes(_ n: Int) -> [UInt8]? {
        guard n >= 0, pos + n <= b.count else { return nil }
        defer { pos += n }
        return Array(b[pos..<pos + n])
    }
}

enum Clock {
    private static let timebase: mach_timebase_info_data_t = {
        var tb = mach_timebase_info_data_t()
        mach_timebase_info(&tb)
        return tb
    }()

    /// Monotonic microseconds (same base as mach_absolute_time).
    static func nowUs() -> UInt64 { clock_gettime_nsec_np(CLOCK_UPTIME_RAW) / 1000 }

    static func machToUs(_ t: UInt64) -> UInt64 {
        // ticks * numer / denom = ns. No overflow for years of uptime.
        t &* UInt64(timebase.numer) / UInt64(timebase.denom) / 1000
    }
}

func log(_ s: String) {
    let ts = String(format: "%.3f", Date().timeIntervalSince1970.truncatingRemainder(dividingBy: 100_000))
    print("[\(ts)] \(s)")
}

/// Parsed UDP 0x19 Telemetry packet (104 B LE payload for schema 1, 112 B for schema 2).
struct ClientTelemetry {
    let schema: UInt8
    let flags: UInt8
    let intervalMs: UInt16
    let seq: UInt32
    let lastFrameId: UInt32
    let rttMinUs: UInt32
    let rttP95Us: UInt32
    let capToRxAvgUs: UInt32
    let capToRxP95Us: UInt32
    let reasmAvgUs: UInt32
    let reasmP95Us: UInt32
    let queueAvgUs: UInt32
    let queueP95Us: UInt32
    let decodeAvgUs: UInt32
    let decodeP95Us: UInt32
    let presentAvgUs: UInt32
    let presentP95Us: UInt32
    let e2eAvgUs: UInt32
    let e2eP95Us: UInt32
    // Cumulative counters (u32 wrapping).
    let framesRx: UInt32
    let framesRendered: UInt32
    let dropsNet: UInt32
    let dropsDecode: UInt32
    let nacksSent: UInt32
    let keyframeReqs: UInt32
    let pktsExpected: UInt32
    let pktsMissingOrig: UInt32
    // Window max queue depths.
    let mftQueuedMax: UInt16
    let decodeQueueMax: UInt16
    // Schema 2: the same loss counters for large frames only (0 from a schema-1 client).
    var pktsExpectedBig: UInt32 = 0
    var pktsMissingBig: UInt32 = 0

    var clockValid: Bool { flags & 0x01 != 0 }
    var vsync: Bool { flags & 0x02 != 0 }
    var tearing: Bool { flags & 0x04 != 0 }

    static func parse(from reader: inout Reader) -> ClientTelemetry? {
        guard reader.remaining >= P.telemetryPayloadLen else { return nil }
        guard let schema = reader.u8(), schema >= 1,
              let flags = reader.u8(),
              let intervalMs = reader.u16(),
              let seq = reader.u32(),
              let lastFrameId = reader.u32(),
              let rttMinUs = reader.u32(),
              let rttP95Us = reader.u32(),
              let capToRxAvgUs = reader.u32(),
              let capToRxP95Us = reader.u32(),
              let reasmAvgUs = reader.u32(),
              let reasmP95Us = reader.u32(),
              let queueAvgUs = reader.u32(),
              let queueP95Us = reader.u32(),
              let decodeAvgUs = reader.u32(),
              let decodeP95Us = reader.u32(),
              let presentAvgUs = reader.u32(),
              let presentP95Us = reader.u32(),
              let e2eAvgUs = reader.u32(),
              let e2eP95Us = reader.u32(),
              let framesRx = reader.u32(),
              let framesRendered = reader.u32(),
              let dropsNet = reader.u32(),
              let dropsDecode = reader.u32(),
              let nacksSent = reader.u32(),
              let keyframeReqs = reader.u32(),
              let pktsExpected = reader.u32(),
              let pktsMissingOrig = reader.u32(),
              let mftQueuedMax = reader.u16(),
              let decodeQueueMax = reader.u16() else { return nil }
        var t = ClientTelemetry(
            schema: schema, flags: flags, intervalMs: intervalMs, seq: seq, lastFrameId: lastFrameId,
            rttMinUs: rttMinUs, rttP95Us: rttP95Us,
            capToRxAvgUs: capToRxAvgUs, capToRxP95Us: capToRxP95Us,
            reasmAvgUs: reasmAvgUs, reasmP95Us: reasmP95Us,
            queueAvgUs: queueAvgUs, queueP95Us: queueP95Us,
            decodeAvgUs: decodeAvgUs, decodeP95Us: decodeP95Us,
            presentAvgUs: presentAvgUs, presentP95Us: presentP95Us,
            e2eAvgUs: e2eAvgUs, e2eP95Us: e2eP95Us,
            framesRx: framesRx, framesRendered: framesRendered,
            dropsNet: dropsNet, dropsDecode: dropsDecode,
            nacksSent: nacksSent, keyframeReqs: keyframeReqs,
            pktsExpected: pktsExpected, pktsMissingOrig: pktsMissingOrig,
            mftQueuedMax: mftQueuedMax, decodeQueueMax: decodeQueueMax
        )
        if schema >= 2, let eb = reader.u32(), let mb = reader.u32() {
            t.pktsExpectedBig = eb
            t.pktsMissingBig = mb
        }
        return t
    }
}

/// Encodes TCP 0x0C StreamTargets (exact 12 B LE payload).
enum StreamTargetsPacket {
    static func encode(reason: UInt8, fps: UInt16, kbps: UInt32, revision: UInt32) -> [UInt8] {
        var w = Writer(capacity: 12)
        w.u8(P.streamTargetsSchema)
        w.u8(reason)
        w.u16(fps)
        w.u32(kbps)
        w.u32(revision)
        return w.bytes
    }

    static func reasonName(_ r: UInt8) -> String {
        switch r {
        case P.reasonInit: return "init"
        case P.reasonEncode: return "encode"
        case P.reasonDecode: return "decode"
        case P.reasonNetwork: return "network"
        case P.reasonProbe: return "probe"
        case P.reasonRollback: return "rollback"
        default: return "unknown(\(r))"
        }
    }
}

/// Compact per-stage duration sampler (microseconds) yielding count, avg, p95, max.
struct StageSummary {
    let count: Int
    let sumUs: UInt64
    let avgUs: UInt64
    let p95Us: UInt64
    let maxUs: UInt64
}

struct StageSampler {
    private var samples: [UInt64] = []
    private var count = 0
    private var sumUs: UInt64 = 0
    private var maxUs: UInt64 = 0
    private let cap: Int

    init(capacity: Int = 512) {
        self.cap = capacity
        samples.reserveCapacity(min(capacity, 128))
    }

    mutating func record(_ us: UInt64) {
        count += 1
        sumUs &+= us
        if us > maxUs { maxUs = us }
        if samples.count < cap {
            samples.append(us)
        } else {
            // Simple stride overwrite to keep bounded memory without allocation.
            samples[count % cap] = us
        }
    }

    mutating func take() -> StageSummary {
        defer {
            samples.removeAll(keepingCapacity: true)
            count = 0
            sumUs = 0
            maxUs = 0
        }
        guard count > 0 else {
            return StageSummary(count: 0, sumUs: 0, avgUs: 0, p95Us: 0, maxUs: 0)
        }
        let avg = sumUs / UInt64(count)
        let p95: UInt64
        if samples.isEmpty {
            p95 = avg
        } else {
            samples.sort()
            let idx = min(samples.count - 1, max(0, (samples.count * 95 + 99) / 100 - 1))
            p95 = samples[idx]
        }
        return StageSummary(count: count, sumUs: sumUs, avgUs: avg, p95Us: p95, maxUs: maxUs)
    }
}
