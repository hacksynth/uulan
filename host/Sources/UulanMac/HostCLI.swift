import AppKit
import ApplicationServices
import CoreGraphics
import Darwin
import Foundation

/// The `uulan-host` command: the Mac host without any UI (logs its password), plus the
/// headless `--viewer-test`. The app with the main window is the Rust `uulan` program,
/// which links this library and calls the C functions in FFI.swift.
public func uulanHostMain() -> Never {
    setvbuf(stdout, nil, _IOLBF, 0)
    AwdlGuard.shared.restoreLeftover()

    func usage() -> Never {
        print("""
        uulan-host — low-latency LAN screen streaming host (macOS), command-line version

        usage: uulan-host [options]
          --port N          TCP control port (UDP uses N+1). default 47800
          --password S      password for this run (default: the one saved in the app's config)
          --max-fps N          upper bound for the client's fps request. default 144
          --max-bitrate K      upper bound in kbps. default 400000
          --scroll-scale F     pixels per 1/120 wheel unit. default 0.4
          --telemetry-log P    JSONL telemetry log path (empty disables). default ~/Library/Logs/uulan/telemetry.jsonl
          --pace-mbps N        cap the video send rate in Mbit/s (100-900; adaptive pacing only goes lower).
          --encode-lead-ms X   just-in-time encoder submission lead (default 2; 0 = queue the next frame at once).
          --fast-scale         window-sized streams: scale during capture (no extra latency, softer text)
                               instead of GPU area averaging (crisper, about +4 ms)

        viewer check (the viewer window itself is in the uulan app):
          --viewer-test ADDR        headless: connect, decode for --seconds N (default 6), print
                                    stats, no input sent. Needs --connect-password. Options:
                                    --codec h264|hevc, --fps N, --display ID, --viewport WxH (sent
                                    halfway), --png PATH (last frame)
        """)
        exit(0)
    }

    var opts = HostOptions()
    var passwordOverride: String?
    var connectAddr: String?
    var connectPassword: String?
    var viewerTest = false
    var testSeconds = 6.0
    var testCodec: String?
    var testPng: String?
    var testViewport: (Int, Int)?
    var testFps: Int?
    var testDisplay: UInt32 = 0
    var args = Array(CommandLine.arguments.dropFirst())
    while !args.isEmpty {
        let a = args.removeFirst()
        func next() -> String {
            guard !args.isEmpty else { print("missing value for \(a)"); exit(2) }
            return args.removeFirst()
        }
        switch a {
        case "--port": opts.port = UInt16(next()) ?? opts.port
        case "--password": passwordOverride = next()
        case "--no-menubar": break   // there is no menu bar item any more
        case "--max-fps": opts.maxFps = Int(next()) ?? opts.maxFps
        case "--max-bitrate": opts.maxBitrateKbps = Int(next()) ?? opts.maxBitrateKbps
        case "--scroll-scale": opts.scrollScale = Double(next()) ?? opts.scrollScale
        case "--telemetry-log": opts.telemetryLogPath = next()
        case "--encode-lead-ms":
            if let v = Double(next()) { VideoEncoder.jitLeadUs = UInt64(max(0, min(20, v)) * 1000) }
        case "--fast-scale": Downscaler.fastScale = true
        case "--pace-mbps":
            if let v = Int(next()) { PaceController.maxMbps = min(900, max(100, v)) }
        case "--connect-password": connectPassword = next()
        case "--viewer-test": connectAddr = next(); viewerTest = true
        case "--seconds": testSeconds = Double(next()) ?? testSeconds
        case "--codec": testCodec = next().lowercased()
        case "--png": testPng = next()
        case "--fps": testFps = Int(next())
        case "--display": testDisplay = UInt32(next()) ?? 0
        case "--viewport":
            let v = next().split(separator: "x").compactMap { Int($0) }
            if v.count == 2 { testViewport = (v[0], v[1]) }
        case "-h", "--help": usage()
        default: print("unknown option \(a)"); usage()
        }
    }

    if viewerTest {
        guard let addr = connectAddr, let (host, port) = ViewerParams.splitAddress(addr), let pw = connectPassword else {
            print("--viewer-test needs ADDR and --connect-password"); exit(2)
        }
        var p = ViewerParams(host: host, port: port, password: pw)
        p.fps = testFps ?? 60
        p.kbps = ViewerParams.kbps(width: 2560, height: 1440, fps: p.fps, quality: 2)
        p.hevc = testCodec == "hevc"
        p.displayId = testDisplay
        runViewerTest(p, seconds: testSeconds, png: testPng, viewport: testViewport)
    }

    var password: String
    if let pw = passwordOverride, !pw.isEmpty {
        password = pw
    } else if let saved = AppConfig.hostPassword(), !saved.isEmpty {
        password = saved
    } else {
        password = String(format: "%06d", Int.random(in: 0..<1_000_000))
    }

    // Connect to WindowServer (needed for NSCursor.currentSystem) without showing a Dock icon.
    let app = NSApplication.shared
    app.setActivationPolicy(.accessory)

    HostPermissions.request()

    let host: MacHost
    do {
        host = try MacHost.start(opts: opts, password: password)
    } catch {
        log("fatal: \(error)")
        exit(1)
    }
    log("password: \(password)")
    withExtendedLifetime(host) { app.run() }
    exit(0)
}

/// Addresses for the log and the app's 本机 page ("192.168.1.20 (en0)").
func localIPv4s() -> [String] {
    var result: [String] = []
    var ifap: UnsafeMutablePointer<ifaddrs>?
    guard getifaddrs(&ifap) == 0, let first = ifap else { return result }
    defer { freeifaddrs(ifap) }
    var p: UnsafeMutablePointer<ifaddrs>? = first
    while let cur = p {
        let ifa = cur.pointee
        if let sa = ifa.ifa_addr, sa.pointee.sa_family == UInt8(AF_INET),
           (Int32(ifa.ifa_flags) & IFF_LOOPBACK) == 0, (Int32(ifa.ifa_flags) & IFF_UP) != 0 {
            let name = String(cString: ifa.ifa_name)
            let addr = sa.withMemoryRebound(to: sockaddr_in.self, capacity: 1) { $0.pointee.sin_addr.s_addr }
            let ip = ipString(addr)
            if !ip.hasPrefix("198.18.") && !ip.hasPrefix("169.254.") {   // skip proxy TUN / link-local
                result.append("\(ip) (\(name))")
            }
        }
        p = ifa.ifa_next
    }
    return result
}

/// Screen Recording + Accessibility, which the host needs to capture and to inject input.
enum HostPermissions {
    static var screenRecording: Bool { CGPreflightScreenCaptureAccess() }
    static var accessibility: Bool { AXIsProcessTrusted() }

    /// Asks once per missing permission (the system shows its own prompt).
    static func request() {
        if !CGPreflightScreenCaptureAccess() {
            log("Screen Recording permission missing — requesting (System Settings > Privacy & Security > Screen Recording)")
            CGRequestScreenCaptureAccess()
        }
        let axOptions = [kAXTrustedCheckOptionPrompt.takeUnretainedValue() as String: true] as CFDictionary
        if !AXIsProcessTrustedWithOptions(axOptions) {
            log("Accessibility permission missing — keyboard/mouse control won't work until it is granted " +
                "(System Settings > Privacy & Security > Accessibility)")
        }
    }

    static func openSettings(_ kind: Int32) {
        let pane = kind == 0 ? "Privacy_ScreenCapture" : "Privacy_Accessibility"
        if let url = URL(string: "x-apple.systempreferences:com.apple.preference.security?\(pane)") {
            NSWorkspace.shared.open(url)
        }
    }
}

/// The running host: TCP control + UDP media + LAN discovery. Started once; "允许被控" off
/// only stops answering (sockets stay bound so turning it back on can't fail on a busy port).
final class MacHost {
    let udp: UdpServer
    let server: ControlServer
    let discovery: DiscoveryResponder?

    private init(udp: UdpServer, server: ControlServer, discovery: DiscoveryResponder?) {
        self.udp = udp
        self.server = server
        self.discovery = discovery
    }

    static func start(opts: HostOptions, password: String) throws -> MacHost {
        let udp = try UdpServer(port: opts.port + 1)
        udp.start()
        let server = ControlServer(opts: opts, udp: udp, password: password)
        try server.start()
        var discovery: DiscoveryResponder?
        do {
            let d = try DiscoveryResponder(port: opts.port + 2, tcpPort: opts.port)
            d.start()
            discovery = d
        } catch {
            log("LAN discovery disabled: \(error)")
        }
        log("uulan-host (protocol v\(P.version)) listening on TCP \(opts.port) / UDP \(opts.port + 1), discovery UDP \(opts.port + 2)")
        log("name: \(computerName())")
        log("addresses: \(localIPv4s().joined(separator: ", "))")
        log("telemetry log: \(opts.telemetryLogPath.isEmpty ? "disabled" : opts.telemetryLogPath)")
        for d in DisplayInfo.all() {
            log("display \(d.id): \(d.name) \(d.pixelWidth)x\(d.pixelHeight)\(d.isMain ? " (main)" : "")")
        }
        return MacHost(udp: udp, server: server, discovery: discovery)
    }

    var enabled: Bool {
        get { server.enabled }
        set {
            server.enabled = newValue
            discovery?.enabled = newValue
            log(newValue ? "host: accepting connections" : "host: not accepting connections")
        }
    }
}

/// The app's config.json, read by the standalone `uulan-host` CLI.
enum AppConfig {
    /// host.password from ~/Library/Application Support/uulan/config.json, if any.
    static func hostPassword() -> String? {
        let url = FileManager.default.homeDirectoryForCurrentUser
            .appendingPathComponent("Library/Application Support/uulan/config.json")
        guard let data = try? Data(contentsOf: url),
              let obj = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
              let host = obj["host"] as? [String: Any], let pw = host["password"] as? String, !pw.isEmpty
        else { return nil }
        return pw
    }
}
