import Darwin
import Foundation
import SystemConfiguration

/// Keeps AWDL (awdl0: AirDrop, AirPlay, Continuity) down while a session runs over Wi-Fi.
///
/// While awdl0 is up, the radio follows AWDL's channel sequence (wifip2pd logs it: 5 GHz slots
/// on 149 in China and the US, 44 elsewhere, plus one on 2.4 GHz channel 6). With the access
/// point on another 5 GHz channel (measured: 64 at 160 MHz) the radio leaves it for ~90 ms every
/// 524 ms; the AP buffers only ~200 KB for the Mac meanwhile, so 10-15 % of a 50-100 Mbit/s
/// stream is lost in bursts, and what the Mac sends waits. With the AP on AWDL's channel (149 at
/// 80 MHz) the same tests showed no loss and no gap over 16 ms up to 300 Mbit/s: then this only
/// matters if the router moves. Sessions over a wired interface leave it alone.
///
/// Needs root, through sudo with a NOPASSWD rule for exactly `/sbin/ifconfig awdl0 down` and
/// `/sbin/ifconfig awdl0 up` (tools/awdl-permission.sh installs it). Without the rule it logs
/// once and does nothing. The system brings awdl0 back up by itself (AirDrop opened, Wi-Fi
/// rejoined, wake), so it's checked every second while held. It comes back up when the last
/// session ends, or at the next start (`restoreLeftover`) if the app died meanwhile.
final class AwdlGuard {
    static let shared = AwdlGuard()

    /// One session's claim; `release()` is idempotent.
    final class Hold {
        private var released = false
        private let lock = NSLock()
        fileprivate init() {}
        func release() {
            lock.lock()
            let was = released
            released = true
            lock.unlock()
            if !was { AwdlGuard.shared.drop() }
        }
    }

    private static let iface = "awdl0"
    private static let ifconfig = "/sbin/ifconfig"
    private static let checkInterval = DispatchTimeInterval.seconds(1)
    /// A session that ends is often followed at once by the next one (a reconnect with new
    /// settings): AWDL stays down this long before it comes back.
    private static let restoreGrace = DispatchTimeInterval.seconds(5)

    private let q = DispatchQueue(label: "uulan.awdl", qos: .utility)
    // All on `q`.
    private var holders = 0
    private var downedByUs = false
    private var denied = false
    private var reDowns = 0
    private var timer: DispatchSourceTimer?
    private var pendingRestore: DispatchWorkItem?
    private var exitHookInstalled = false

    private let marker: URL = FileManager.default.homeDirectoryForCurrentUser
        .appendingPathComponent("Library/Application Support/uulan/awdl-down")

    private init() {}

    /// A session started on socket `fd`: holds AWDL down if the socket's local address is on a
    /// Wi-Fi interface. Returns nil (nothing to release) otherwise.
    func hold(fd: Int32, label: String) -> Hold? {
        guard let local = Self.localAddress(fd), let ifname = Self.interfaceName(for: local),
              Self.wifiInterfaces().contains(ifname) else { return nil }
        let h = Hold()
        q.async { [self] in
            holders += 1
            guard holders == 1 else { return }
            if let p = pendingRestore {
                // Within the grace period of the last session: still held, nothing to do.
                p.cancel()
                pendingRestore = nil
                if timer != nil { return }
            }
            log("awdl: \(label) runs over Wi-Fi (\(ifname))")
            denied = false   // the rule may have been installed since
            enforce()
            let t = DispatchSource.makeTimerSource(queue: q)
            t.schedule(deadline: .now() + Self.checkInterval, repeating: Self.checkInterval)
            t.setEventHandler { [weak self] in self?.enforce() }
            t.resume()
            timer = t
        }
        return h
    }

    /// At startup: AWDL left down by a run that ended without restoring it comes back up.
    /// Also arranges for `restoreAtExit` to run when the process exits normally.
    func restoreLeftover() {
        q.async { [self] in
            if !exitHookInstalled {
                exitHookInstalled = true
                atexit { AwdlGuard.shared.restoreAtExit() }
            }
            guard holders == 0, pendingRestore == nil,
                  FileManager.default.fileExists(atPath: marker.path) else { return }
            downedByUs = true
            restore(why: "left down by an earlier run")
        }
    }

    private func drop() {
        q.async { [self] in
            holders -= 1
            guard holders == 0 else { return }
            let w = DispatchWorkItem { [self] in
                guard holders == 0 else { return }
                pendingRestore = nil
                timer?.cancel()
                timer = nil
                restore(why: "session ended")
            }
            pendingRestore = w
            q.asyncAfter(deadline: .now() + Self.restoreGrace, execute: w)
        }
    }

    /// At exit: AWDL comes back now, not after the grace period (or at the next start).
    func restoreAtExit() {
        q.sync {
            pendingRestore?.cancel()
            pendingRestore = nil
            timer?.cancel()
            timer = nil
            restore(why: "exiting")
        }
    }

    /// Down if it's up (and sudo allows it).
    private func enforce() {
        guard !denied, Self.isUp(Self.iface) else { return }
        if run(["-n", Self.ifconfig, Self.iface, "down"]) {
            if !downedByUs {
                downedByUs = true
                try? FileManager.default.createDirectory(at: marker.deletingLastPathComponent(), withIntermediateDirectories: true)
                FileManager.default.createFile(atPath: marker.path, contents: nil)
                log("awdl: turned off for the session (AirDrop / AirPlay / Continuity until it ends)")
            } else {
                reDowns += 1
                if reDowns <= 3 || reDowns % 20 == 0 { log("awdl: came back up, turned off again (\(reDowns)x)") }
            }
        } else {
            denied = true
            log("awdl: is on; unless the router's 5 GHz channel is AWDL's (149 in China), Wi-Fi stalls ~90 ms " +
                "every half second. uulan may not turn it off (run tools/awdl-permission.sh once to allow it)")
        }
    }

    private func restore(why: String) {
        guard downedByUs else { return }
        if !Self.isUp(Self.iface) && !run(["-n", Self.ifconfig, Self.iface, "up"]) {
            log("awdl: could not turn it back on (sudo refused): run `sudo ifconfig awdl0 up`")
            return
        }
        downedByUs = false
        reDowns = 0
        try? FileManager.default.removeItem(at: marker)
        log("awdl: turned back on (\(why))")
    }

    /// /usr/bin/sudo with `args`, no terminal: true if it exited 0.
    private func run(_ args: [String]) -> Bool {
        var fa: posix_spawn_file_actions_t?
        posix_spawn_file_actions_init(&fa)
        defer { posix_spawn_file_actions_destroy(&fa) }
        for fd: Int32 in [0, 1, 2] {
            posix_spawn_file_actions_addopen(&fa, fd, "/dev/null", fd == 0 ? O_RDONLY : O_WRONLY, 0)
        }
        let argv = (["/usr/bin/sudo"] + args).map { strdup($0) } + [nil]
        defer { argv.forEach { free($0) } }
        var pid: pid_t = 0
        guard posix_spawn(&pid, "/usr/bin/sudo", &fa, nil, argv, environ) == 0 else { return false }
        var status: Int32 = 0
        while waitpid(pid, &status, 0) < 0 && errno == EINTR {}
        return status == 0
    }

    // MARK: interfaces

    private static func localAddress(_ fd: Int32) -> in_addr_t? {
        var sa = sockaddr_in()
        var len = socklen_t(MemoryLayout<sockaddr_in>.size)
        let r = withUnsafeMutablePointer(to: &sa) {
            $0.withMemoryRebound(to: sockaddr.self, capacity: 1) { getsockname(fd, $0, &len) }
        }
        guard r == 0, sa.sin_family == sa_family_t(AF_INET) else { return nil }
        return sa.sin_addr.s_addr
    }

    private static func interfaceName(for addr: in_addr_t) -> String? {
        var ifap: UnsafeMutablePointer<ifaddrs>?
        guard getifaddrs(&ifap) == 0 else { return nil }
        defer { freeifaddrs(ifap) }
        var p = ifap
        while let cur = p {
            let ifa = cur.pointee
            if let sa = ifa.ifa_addr, sa.pointee.sa_family == UInt8(AF_INET),
               sa.withMemoryRebound(to: sockaddr_in.self, capacity: 1, { $0.pointee.sin_addr.s_addr }) == addr {
                return String(cString: ifa.ifa_name)
            }
            p = ifa.ifa_next
        }
        return nil
    }

    private static func isUp(_ name: String) -> Bool {
        var ifap: UnsafeMutablePointer<ifaddrs>?
        guard getifaddrs(&ifap) == 0 else { return false }
        defer { freeifaddrs(ifap) }
        var p = ifap
        while let cur = p {
            if String(cString: cur.pointee.ifa_name) == name { return Int32(cur.pointee.ifa_flags) & IFF_UP != 0 }
            p = cur.pointee.ifa_next
        }
        return false
    }

    static func wifiInterfaces() -> Set<String> {
        var out = Set<String>()
        for i in SCNetworkInterfaceCopyAll() as? [SCNetworkInterface] ?? [] {
            if let bsd = SCNetworkInterfaceGetBSDName(i) as String?, let type = SCNetworkInterfaceGetInterfaceType(i),
               CFEqual(type, kSCNetworkInterfaceTypeIEEE80211) {
                out.insert(bsd)
            }
        }
        return out
    }
}
