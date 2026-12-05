import Darwin
import Foundation
import SystemConfiguration

/// Answers LAN discovery broadcasts so clients can list this Mac without typing an IP.
/// The reply carries no secrets: name, control port and the display list.
final class DiscoveryResponder {
    private let fd: Int32
    private let tcpPort: UInt16
    private let lock = NSLock()
    private var _enabled = true

    /// Off: discovery requests get no reply (the app's 允许被控 switch).
    var enabled: Bool {
        get { lock.lock(); defer { lock.unlock() }; return _enabled }
        set { lock.lock(); _enabled = newValue; lock.unlock() }
    }

    init(port: UInt16, tcpPort: UInt16) throws {
        self.tcpPort = tcpPort
        fd = socket(AF_INET, SOCK_DGRAM, 0)
        guard fd >= 0 else { throw HostError.socket("discovery socket: \(errno)") }
        var one: Int32 = 1
        setsockopt(fd, SOL_SOCKET, SO_REUSEADDR, &one, socklen_t(MemoryLayout<Int32>.size))
        setsockopt(fd, SOL_SOCKET, SO_REUSEPORT, &one, socklen_t(MemoryLayout<Int32>.size))
        var addr = sockaddr_in()
        addr.sin_len = UInt8(MemoryLayout<sockaddr_in>.size)
        addr.sin_family = sa_family_t(AF_INET)
        addr.sin_port = port.bigEndian
        addr.sin_addr.s_addr = INADDR_ANY
        let r = withUnsafePointer(to: &addr) {
            $0.withMemoryRebound(to: sockaddr.self, capacity: 1) { bind(fd, $0, socklen_t(MemoryLayout<sockaddr_in>.size)) }
        }
        guard r == 0 else { throw HostError.socket("discovery bind :\(port): errno \(errno)") }
    }

    func start() {
        let t = Thread { [self] in loop() }
        t.name = "uulan.discovery"
        t.start()
    }

    private func loop() {
        var buf = [UInt8](repeating: 0, count: 512)
        while true {
            var from = sockaddr_in()
            var len = socklen_t(MemoryLayout<sockaddr_in>.size)
            let n = buf.withUnsafeMutableBytes { bp in
                withUnsafeMutablePointer(to: &from) { fp in
                    fp.withMemoryRebound(to: sockaddr.self, capacity: 1) { recvfrom(fd, bp.baseAddress, bp.count, 0, $0, &len) }
                }
            }
            guard n >= P.udpHeader, enabled else { continue }
            var r = Reader(Array(buf[0..<n]))
            guard r.u16() == P.magic, r.u8() == P.discoverRequest else { continue }

            var w = Writer(capacity: 256)
            w.udpHeader(type: P.discoverReply, flags: 0, token: 0)
            w.u16(P.version)
            w.u16(tcpPort)
            w.str8(computerName())
            DisplayInfo.encode(DisplayInfo.all(), into: &w)
            // Trailer (ignored by older clients): this Mac's IPv4 addresses and their link kind,
            // so the client can show "Mac wired / Wi-Fi" for the address it connects to.
            let links = Array(localLinks().prefix(16))
            w.u8(UInt8(links.count))
            for l in links {
                let a = l.sAddr   // network byte order in memory
                w.u8(UInt8(truncatingIfNeeded: a)); w.u8(UInt8(truncatingIfNeeded: a >> 8))
                w.u8(UInt8(truncatingIfNeeded: a >> 16)); w.u8(UInt8(truncatingIfNeeded: a >> 24))
                w.u8(l.kind)
            }
            w.u8(P.osMac)
            _ = w.bytes.withUnsafeBytes { bp in
                withUnsafePointer(to: &from) { ap in
                    ap.withMemoryRebound(to: sockaddr.self, capacity: 1) {
                        sendto(fd, bp.baseAddress, bp.count, 0, $0, socklen_t(MemoryLayout<sockaddr_in>.size))
                    }
                }
            }
        }
    }
}

/// Link kind of each up, non-loopback IPv4 address: 1 = wired (Ethernet), 2 = Wi-Fi, 0 = other.
func localLinks() -> [(sAddr: UInt32, kind: UInt8)] {
    var kinds: [String: UInt8] = [:]
    if let all = SCNetworkInterfaceCopyAll() as? [SCNetworkInterface] {
        for i in all {
            guard let bsd = SCNetworkInterfaceGetBSDName(i) as String?,
                  let type = SCNetworkInterfaceGetInterfaceType(i) else { continue }
            if CFEqual(type, kSCNetworkInterfaceTypeIEEE80211) { kinds[bsd] = 2 }
            else if CFEqual(type, kSCNetworkInterfaceTypeEthernet) { kinds[bsd] = 1 }
        }
    }
    var out: [(sAddr: UInt32, kind: UInt8)] = []
    var ifap: UnsafeMutablePointer<ifaddrs>?
    guard getifaddrs(&ifap) == 0, let first = ifap else { return out }
    defer { freeifaddrs(ifap) }
    var p: UnsafeMutablePointer<ifaddrs>? = first
    while let cur = p {
        let ifa = cur.pointee
        if let sa = ifa.ifa_addr, sa.pointee.sa_family == UInt8(AF_INET),
           (Int32(ifa.ifa_flags) & IFF_LOOPBACK) == 0, (Int32(ifa.ifa_flags) & IFF_UP) != 0 {
            let name = String(cString: ifa.ifa_name)
            let addr = sa.withMemoryRebound(to: sockaddr_in.self, capacity: 1) { $0.pointee.sin_addr.s_addr }
            out.append((addr, kinds[name] ?? 0))
        }
        p = ifa.ifa_next
    }
    return out
}
