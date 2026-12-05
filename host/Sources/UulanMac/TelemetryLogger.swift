import Foundation

/// Background JSONL telemetry logger with 16 KiB / 2 s buffered flushing and 20 MiB × 3 rotation.
final class TelemetryLogger {
    static var defaultPath: String {
        FileManager.default.homeDirectoryForCurrentUser
            .appendingPathComponent("Library/Logs/uulan/telemetry.jsonl").path
    }

    private let path: String
    private let enabled: Bool
    private let queue = DispatchQueue(label: "uulan.telemetry.log", qos: .utility)
    private let flushThreshold = 16 * 1024
    private let maxFileBytes: UInt64 = 20 * 1024 * 1024
    private let keepFiles = 3

    private var buffer = Data()
    private var fileHandle: FileHandle?
    private var currentFileSize: UInt64 = 0
    private var flushTimer: DispatchSourceTimer?

    init(path: String) {
        self.path = path
        self.enabled = !path.isEmpty
        guard enabled else { return }
        buffer.reserveCapacity(flushThreshold + 1024)
        queue.async { [weak self] in
            self?.openFileLocked()
            self?.startTimerLocked()
        }
    }

    func logEvent(_ dict: [String: Any]) {
        guard enabled else { return }
        var obj = dict
        if obj["ts_ms"] == nil {
            obj["ts_ms"] = Int64(Date().timeIntervalSince1970 * 1000)
        }
        guard let data = try? JSONSerialization.data(withJSONObject: obj, options: [.sortedKeys]) else { return }
        queue.async { [weak self] in
            guard let self = self else { return }
            self.buffer.append(data)
            self.buffer.append(0x0A)   // '\n'
            if self.buffer.count >= self.flushThreshold {
                self.flushLocked()
            }
        }
    }

    func flushSync() {
        guard enabled else { return }
        queue.sync {
            self.flushLocked()
        }
    }

    func close() {
        guard enabled else { return }
        queue.sync {
            self.flushTimer?.cancel()
            self.flushTimer = nil
            self.flushLocked()
            try? self.fileHandle?.close()
            self.fileHandle = nil
        }
    }

    private func startTimerLocked() {
        let t = DispatchSource.makeTimerSource(queue: queue)
        t.schedule(deadline: .now() + 2, repeating: 2)
        t.setEventHandler { [weak self] in self?.flushLocked() }
        t.resume()
        flushTimer = t
    }

    private func openFileLocked() {
        let fm = FileManager.default
        let url = URL(fileURLWithPath: path)
        let dir = url.deletingLastPathComponent()
        try? fm.createDirectory(at: dir, withIntermediateDirectories: true)
        if !fm.fileExists(atPath: path) {
            fm.createFile(atPath: path, contents: nil)
        }
        guard let fh = try? FileHandle(forWritingTo: url) else { return }
        let end = (try? fh.seekToEnd()) ?? 0
        fileHandle = fh
        currentFileSize = end
    }

    private func rotateIfNeededLocked(incomingBytes: Int) {
        guard currentFileSize + UInt64(incomingBytes) >= maxFileBytes else { return }
        try? fileHandle?.close()
        fileHandle = nil

        let fm = FileManager.default
        // Keep `keepFiles` total: active (`path`), `.1`, `.2` (when keepFiles == 3).
        let oldestIdx = keepFiles - 1
        if oldestIdx >= 1 {
            let oldest = "\(path).\(oldestIdx)"
            try? fm.removeItem(atPath: oldest)
            if oldestIdx > 1 {
                for i in stride(from: oldestIdx - 1, through: 1, by: -1) {
                    let src = "\(path).\(i)"
                    let dst = "\(path).\(i + 1)"
                    if fm.fileExists(atPath: src) {
                        try? fm.removeItem(atPath: dst)
                        try? fm.moveItem(atPath: src, toPath: dst)
                    }
                }
            }
            if fm.fileExists(atPath: path) {
                let first = "\(path).1"
                try? fm.removeItem(atPath: first)
                try? fm.moveItem(atPath: path, toPath: first)
            }
        }
        openFileLocked()
    }

    private func flushLocked() {
        guard !buffer.isEmpty else { return }
        if fileHandle == nil { openFileLocked() }
        rotateIfNeededLocked(incomingBytes: buffer.count)
        guard let fh = fileHandle else {
            buffer.removeAll(keepingCapacity: true)
            return
        }
        do {
            try fh.write(contentsOf: buffer)
            currentFileSize += UInt64(buffer.count)
        } catch {
            try? fh.close()
            fileHandle = nil
        }
        buffer.removeAll(keepingCapacity: true)
    }
}
