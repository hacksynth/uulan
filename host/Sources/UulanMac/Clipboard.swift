import AppKit
import Foundation

/// Two-way plain-text clipboard sync. Polls NSPasteboard (there is no change
/// notification) and ignores the change we caused ourselves.
final class ClipboardSync {
    private let send: (String) -> Void
    private var timer: Timer?
    private var lastChange = 0
    static let maxBytes = 1 << 20 - 64

    init(send: @escaping (String) -> Void) { self.send = send }

    func start() {
        DispatchQueue.main.async { [weak self] in
            guard let self = self else { return }
            self.lastChange = NSPasteboard.general.changeCount
            let t = Timer(timeInterval: 0.4, repeats: true) { [weak self] _ in self?.poll() }
            RunLoop.main.add(t, forMode: .common)
            self.timer = t
        }
    }

    func stop() {
        DispatchQueue.main.async { [weak self] in
            self?.timer?.invalidate()
            self?.timer = nil
        }
    }

    private func poll() {
        let pb = NSPasteboard.general
        guard pb.changeCount != lastChange else { return }
        lastChange = pb.changeCount
        guard let s = pb.string(forType: .string), !s.isEmpty, s.utf8.count <= ClipboardSync.maxBytes else { return }
        send(s)
    }

    /// Text that arrived from the client.
    func apply(_ text: String) {
        DispatchQueue.main.async { [weak self] in
            let pb = NSPasteboard.general
            pb.clearContents()
            pb.setString(text, forType: .string)
            self?.lastChange = pb.changeCount
        }
    }
}
