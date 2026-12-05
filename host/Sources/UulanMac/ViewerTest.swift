import Foundation

/// --viewer-test: connects like the viewer window would, decodes every frame without showing
/// anything and sends no input. Prints per-second stats; saves the last picture as PNG.
func runViewerTest(_ p: ViewerParams, seconds: Double, png: String?, viewport: (Int, Int)?) -> Never {
    log("viewer-test: connecting to \(p.host):\(p.port) (\(p.hevc ? "HEVC" : "H.264"), \(p.fps) fps, \(p.kbps) kbps)")
    let s: ViewerSession
    do {
        s = try ViewerSession.connect(p)
    } catch {
        log("viewer-test: FAILED: \(error)")
        exit(1)
    }
    let i = s.info
    log("viewer-test: HelloAck host=\"\(i.hostName)\" os=\(i.osName) \(i.width)x\(i.height) @ \(i.fps) fps " +
        "\(i.kbps) kbps \(i.hevc ? "HEVC" : "H.264") audio=\(i.audio) clipboard=\(i.clipboard) display=\(i.displayId) " +
        "displays=\(i.displays.map { "\($0.id):\($0.name) \($0.width)x\($0.height)\($0.main ? "*" : "")" })")

    let q = DispatchQueue(label: "viewer-test.decode")
    let dec = TestDecoder(hevc: i.hevc)
    var keys = 0
    var cursors = 0, cursorSets = 0, sizes: [String] = []
    let evLock = NSLock()
    var closedReason: String?
    s.onFrame = { f in
        q.async {
            if f.key { keys += 1 }
            dec.decode(f)
        }
    }
    var audioFrames = 0
    s.onAudio = { _, _, ch, pcm in q.async { audioFrames += pcm.count / (2 * ch) } }
    s.onEvent = { ev in
        evLock.lock(); defer { evLock.unlock() }
        switch ev {
        case .cursorShape: cursors += 1
        case .cursorSet: cursorSets += 1
        case let .streamSize(w, h, first): sizes.append("\(w)x\(h)@\(first)")
        case .clipboard: break
        case let .closed(r): closedReason = r
        }
    }
    s.start()
    let start = Date()
    var last = s.stats()
    var lastDecoded = 0
    var sentViewport = false
    while Date().timeIntervalSince(start) < seconds {
        Thread.sleep(forTimeInterval: 1)
        if let v = viewport, !sentViewport, Date().timeIntervalSince(start) >= seconds / 2 {
            log("viewer-test: viewport \(v.0)x\(v.1)")
            s.viewport(v.0, v.1)
            sentViewport = true
        }
        let st = s.stats()
        let (decoded, errors, size, k) = q.sync { (dec.decoded, dec.errors, dec.lastSize, keys) }
        log(String(format: "viewer-test: %d fps rx, %d decoded, %.1f Mbit/s, rtt %.2f ms, dropped %d, nacks %d, kf req %d, decode errors %d, keyframes %d, picture %dx%d",
                   st.frames - last.frames, decoded - lastDecoded, Double(st.bytes - last.bytes) * 8 / 1e6,
                   Double(st.rttUs) / 1000, st.dropped, st.nacks, st.keyframeRequests, errors, k, size.0, size.1))
        last = st
        lastDecoded = decoded
        evLock.lock(); let r = closedReason; evLock.unlock()
        if let r { log("viewer-test: session closed: \(r)"); break }
    }
    s.close()
    Thread.sleep(forTimeInterval: 0.2)
    let (decoded, errors) = q.sync { (dec.decoded, dec.errors) }
    evLock.lock()
    log("viewer-test: done: decoded \(decoded), errors \(errors), cursor shapes \(cursors), cursor sets \(cursorSets), " +
        "stream sizes \(sizes), audio \(q.sync { audioFrames }) frames")
    evLock.unlock()
    if let png {
        let ok = q.sync { dec.savePNG(png) }
        log("viewer-test: \(ok ? "saved" : "could not save") \(png)")
    }
    exit(decoded > 0 && errors == 0 ? 0 : 3)
}
