import Foundation

extension ViewerParams {
    static let qualities: [Double] = [0.04, 0.08, 0.15, 0.30]

    /// Same rule as the Windows client: bits per pixel per frame by quality, 3-400 Mbit/s.
    static func kbps(width: Int, height: Int, fps: Int, quality: Int) -> Int {
        let bpp = qualities[max(0, min(quality, qualities.count - 1))]
        return max(3_000, min(400_000, Int(Double(width * height * fps) * bpp / 1000)))
    }

    /// "1.2.3.4" or "1.2.3.4:47900".
    static func splitAddress(_ s: String) -> (String, UInt16)? {
        let t = s.trimmingCharacters(in: .whitespaces)
        guard !t.isEmpty else { return nil }
        let parts = t.split(separator: ":")
        if parts.count == 2, let p = UInt16(parts[1]) { return (String(parts[0]), p) }
        return parts.count == 1 ? (t, 47800) : nil
    }
}
