import AVFoundation
import Foundation

/// Plays the host's sound (48 kHz s16 PCM) with a small jitter buffer: waits for 30 ms after an
/// underrun, and drops back to 40 ms whenever more than 120 ms piles up.
final class AudioPlayer {
    private let engine = AVAudioEngine()
    private var node: AVAudioSourceNode?
    private let lock = NSLock()
    private let rate = 48_000
    /// Interleaved stereo float ring.
    private var ring: [Float]
    private var head = 0
    private var queued = 0   // frames
    private var playing = false
    private var lastSeq: UInt32 = 0
    private(set) var lost = 0

    init() {
        ring = [Float](repeating: 0, count: 48_000 * 2)   // 1 s
    }

    func start() -> Bool {
        guard let fmt = AVAudioFormat(standardFormatWithSampleRate: Double(rate), channels: 2) else { return false }
        let n = AVAudioSourceNode(format: fmt) { [unowned self] _, _, frameCount, abl -> OSStatus in
            render(Int(frameCount), UnsafeMutableAudioBufferListPointer(abl))
            return noErr
        }
        node = n
        engine.attach(n)
        engine.connect(n, to: engine.mainMixerNode, format: fmt)
        do {
            try engine.start()
            return true
        } catch {
            log("viewer: audio output failed: \(error)")
            return false
        }
    }

    func stop() {
        engine.stop()
        engine.reset()
        if let n = node {
            engine.detach(n)
            node = nil
        }
    }

    /// UDP thread. `pcm`: s16 little-endian interleaved.
    func push(seq: UInt32, rate r: Int, channels ch: Int, pcm: UnsafeRawBufferPointer) {
        guard r == rate, ch > 0 else { return }
        let frames = pcm.count / (2 * ch)
        lock.lock(); defer { lock.unlock() }
        if lastSeq != 0 {
            let gap = seq &- lastSeq &- 1
            if gap >= 1000 { return }   // late duplicate / reordered
            lost += Int(gap)
        }
        lastSeq = seq
        let cap = ring.count / 2
        for i in 0..<frames {
            let l = Int16(littleEndian: pcm.loadUnaligned(fromByteOffset: (i * ch) * 2, as: Int16.self))
            let rr = ch > 1 ? Int16(littleEndian: pcm.loadUnaligned(fromByteOffset: (i * ch + 1) * 2, as: Int16.self)) : l
            if queued == cap { head = (head + 1) % cap; queued -= 1 }
            let w = (head + queued) % cap
            ring[2 * w] = Float(l) / 32768
            ring[2 * w + 1] = Float(rr) / 32768
            queued += 1
        }
        // Never let latency build up.
        if queued > rate * 120 / 1000 {
            let target = rate * 40 / 1000
            head = (head + queued - target) % cap
            queued = target
        }
    }

    private func render(_ frames: Int, _ abl: UnsafeMutableAudioBufferListPointer) {
        guard abl.count >= 2,
              let l = abl[0].mData?.assumingMemoryBound(to: Float.self),
              let r = abl[1].mData?.assumingMemoryBound(to: Float.self) else { return }
        lock.lock(); defer { lock.unlock() }
        if !playing {
            if queued < rate * 30 / 1000 {
                for i in 0..<frames { l[i] = 0; r[i] = 0 }
                return
            }
            playing = true
        }
        let cap = ring.count / 2
        let n = min(frames, queued)
        for i in 0..<n {
            let k = (head + i) % cap
            l[i] = ring[2 * k]
            r[i] = ring[2 * k + 1]
        }
        for i in n..<frames { l[i] = 0; r[i] = 0 }
        head = (head + n) % cap
        queued -= n
        if n < frames { playing = false }   // underrun: rebuffer
    }
}
