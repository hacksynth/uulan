import AVFoundation
import CoreImage
import CoreMedia
import Foundation
import ImageIO
import VideoToolbox

/// Annex-B access units (3- or 4-byte start codes, parameter sets in-band on keyframes)
/// -> length-prefixed CMSampleBuffers with a format description built from those parameter sets.
final class SampleBuilder {
    let hevc: Bool
    private var paramSets: [[UInt8]] = []
    private(set) var format: CMVideoFormatDescription?

    init(hevc: Bool) { self.hevc = hevc }

    /// NAL unit ranges (without start codes).
    static func nalRanges(_ d: [UInt8]) -> [Range<Int>] {
        var out: [Range<Int>] = []
        var starts: [(code: Int, nal: Int)] = []
        let n = d.count
        var i = 0
        while i + 3 <= n {
            if d[i] == 0 && d[i + 1] == 0 {
                if d[i + 2] == 1 {
                    starts.append((i, i + 3)); i += 3; continue
                }
                if d[i + 2] == 0 && i + 3 < n && d[i + 3] == 1 {
                    starts.append((i, i + 4)); i += 4; continue
                }
            }
            i += 1
        }
        for (k, s) in starts.enumerated() {
            let end = k + 1 < starts.count ? starts[k + 1].code : n
            if end > s.nal { out.append(s.nal..<end) }
        }
        return out
    }

    private func nalType(_ b: UInt8) -> Int { hevc ? Int((b >> 1) & 0x3F) : Int(b & 0x1F) }
    private func isParamSet(_ t: Int) -> Bool { hevc ? (32...34).contains(t) : (t == 7 || t == 8) }
    private func isDelimiter(_ t: Int) -> Bool { hevc ? t == 35 : t == 9 }

    func build(_ f: VideoFrame) -> CMSampleBuffer? {
        let d = f.data
        var ps: [(Int, [UInt8])] = []
        var units: [Range<Int>] = []
        for r in Self.nalRanges(d) {
            let t = nalType(d[r.lowerBound])
            if isParamSet(t) {
                ps.append((t, Array(d[r])))
            } else if !isDelimiter(t) {
                units.append(r)
            }
        }
        if !ps.isEmpty {
            // VPS < SPS < PPS (H.264: SPS 7 < PPS 8); keep the first of each kind.
            var seen = Set<Int>()
            let sets = ps.sorted { $0.0 < $1.0 }.filter { seen.insert($0.0).inserted }.map { $0.1 }
            if sets != paramSets {
                if let fmt = makeFormat(sets) {
                    format = fmt
                    paramSets = sets
                    let dim = CMVideoFormatDescriptionGetDimensions(fmt)
                    log("viewer: \(hevc ? "HEVC" : "H.264") stream \(dim.width)x\(dim.height)")
                } else {
                    log("viewer: bad parameter sets in frame \(f.id)")
                }
            }
        }
        guard let fmt = format, !units.isEmpty else { return nil }

        let total = units.reduce(0) { $0 + 4 + $1.count }
        var block: CMBlockBuffer?
        guard CMBlockBufferCreateWithMemoryBlock(
            allocator: kCFAllocatorDefault, memoryBlock: nil, blockLength: total, blockAllocator: kCFAllocatorDefault,
            customBlockSource: nil, offsetToData: 0, dataLength: total, flags: kCMBlockBufferAssureMemoryNowFlag,
            blockBufferOut: &block) == noErr, let bb = block else { return nil }
        var ptr: UnsafeMutablePointer<CChar>?
        guard CMBlockBufferGetDataPointer(bb, atOffset: 0, lengthAtOffsetOut: nil, totalLengthOut: nil, dataPointerOut: &ptr) == noErr,
              let base = ptr else { return nil }
        let dst = UnsafeMutableRawPointer(base)
        var off = 0
        d.withUnsafeBytes { src in
            for r in units {
                let len = UInt32(r.count).bigEndian
                withUnsafeBytes(of: len) { dst.advanced(by: off).copyMemory(from: $0.baseAddress!, byteCount: 4) }
                dst.advanced(by: off + 4).copyMemory(from: src.baseAddress! + r.lowerBound, byteCount: r.count)
                off += 4 + r.count
            }
        }

        var sb: CMSampleBuffer?
        var size = total
        guard CMSampleBufferCreateReady(
            allocator: kCFAllocatorDefault, dataBuffer: bb, formatDescription: fmt, sampleCount: 1,
            sampleTimingEntryCount: 0, sampleTimingArray: nil, sampleSizeEntryCount: 1, sampleSizeArray: &size,
            sampleBufferOut: &sb) == noErr, let sample = sb else { return nil }
        if let atts = CMSampleBufferGetSampleAttachmentsArray(sample, createIfNecessary: true),
           CFArrayGetCount(atts) > 0 {
            let dict = unsafeBitCast(CFArrayGetValueAtIndex(atts, 0), to: CFMutableDictionary.self)
            CFDictionarySetValue(dict, Unmanaged.passUnretained(kCMSampleAttachmentKey_DisplayImmediately).toOpaque(),
                                 Unmanaged.passUnretained(kCFBooleanTrue).toOpaque())
            if !f.key {
                CFDictionarySetValue(dict, Unmanaged.passUnretained(kCMSampleAttachmentKey_NotSync).toOpaque(),
                                     Unmanaged.passUnretained(kCFBooleanTrue).toOpaque())
            }
        }
        return sample
    }

    private func makeFormat(_ sets: [[UInt8]]) -> CMVideoFormatDescription? {
        var fmt: CMVideoFormatDescription?
        let bufs = sets.map { Data($0) }
        let status: OSStatus = bufs.withPointers { ptrs, sizes in
            if hevc {
                return CMVideoFormatDescriptionCreateFromHEVCParameterSets(
                    allocator: kCFAllocatorDefault, parameterSetCount: sets.count, parameterSetPointers: ptrs,
                    parameterSetSizes: sizes, nalUnitHeaderLength: 4, extensions: nil, formatDescriptionOut: &fmt)
            }
            return CMVideoFormatDescriptionCreateFromH264ParameterSets(
                allocator: kCFAllocatorDefault, parameterSetCount: sets.count, parameterSetPointers: ptrs,
                parameterSetSizes: sizes, nalUnitHeaderLength: 4, formatDescriptionOut: &fmt)
        }
        return status == noErr ? fmt : nil
    }
}

private extension Array where Element == Data {
    /// Stable base pointers + sizes for the C parameter-set APIs.
    func withPointers<R>(_ body: (UnsafePointer<UnsafePointer<UInt8>>, UnsafePointer<Int>) -> R) -> R {
        let copies = map { d -> UnsafeMutablePointer<UInt8> in
            let p = UnsafeMutablePointer<UInt8>.allocate(capacity: Swift.max(d.count, 1))
            d.copyBytes(to: p, count: d.count)
            return p
        }
        defer { copies.forEach { $0.deallocate() } }
        let ptrs = copies.map { UnsafePointer($0) }
        let sizes = map { $0.count }
        return ptrs.withUnsafeBufferPointer { p in sizes.withUnsafeBufferPointer { s in body(p.baseAddress!, s.baseAddress!) } }
    }
}

/// Hardware decode + display through AVSampleBufferDisplayLayer, each frame shown as soon as it
/// is decoded (no timebase).
final class VideoRenderer {
    let layer = AVSampleBufferDisplayLayer()
    private let queue = DispatchQueue(label: "uulan.viewer.video", qos: .userInteractive)
    private var builder: SampleBuilder
    private var needKey = false
    private var requestKeyframe: () -> Void
    private let lock = NSLock()
    private var shown = 0
    private var failures = 0

    init(hevc: Bool, requestKeyframe: @escaping () -> Void) {
        builder = SampleBuilder(hevc: hevc)
        self.requestKeyframe = requestKeyframe
        layer.videoGravity = .resizeAspect
        layer.backgroundColor = CGColor(gray: 0, alpha: 1)
    }

    /// Any thread.
    func push(_ f: VideoFrame) {
        queue.async { [self] in enqueue(f) }
    }

    /// Frames handed to the layer since the last call.
    func takeShown() -> (Int, Int) {
        lock.lock(); defer { shown = 0; lock.unlock() }
        return (shown, failures)
    }

    /// Resets decoder state and keyframe callback for an in-place reconnect (codec/resolution change).
    func reset(hevc: Bool, requestKeyframe: @escaping () -> Void) {
        queue.sync {
            layer.sampleBufferRenderer.flush(removingDisplayedImage: builder.hevc != hevc, completionHandler: nil)
            builder = SampleBuilder(hevc: hevc)
            self.requestKeyframe = requestKeyframe
            needKey = false
            lock.lock()
            shown = 0
            failures = 0
            lock.unlock()
        }
    }

    private func enqueue(_ f: VideoFrame) {
        let r = layer.sampleBufferRenderer
        if r.status == .failed {
            log("viewer: decoder failed (\(r.error.map { "\($0)" } ?? "?")), flushing")
            r.flush()
            needKey = true
            lock.lock(); failures += 1; lock.unlock()
            requestKeyframe()
        }
        if needKey && !f.key { return }
        guard let sb = builder.build(f) else {
            if builder.format == nil { needKey = true; requestKeyframe() }
            return
        }
        needKey = false
        r.enqueue(sb)
        lock.lock(); shown += 1; lock.unlock()
    }
}

/// --viewer-test: decodes with VTDecompressionSession (no window) and keeps the last picture.
final class TestDecoder {
    private let builder: SampleBuilder
    private var session: VTDecompressionSession?
    private var format: CMFormatDescription?
    private(set) var decoded = 0
    private(set) var errors = 0
    private(set) var lastImage: CVPixelBuffer?
    private(set) var lastSize = (0, 0)

    init(hevc: Bool) { builder = SampleBuilder(hevc: hevc) }

    func decode(_ f: VideoFrame) {
        guard let sb = builder.build(f), let fmt = CMSampleBufferGetFormatDescription(sb) else { errors += 1; return }
        if session == nil || format.map({ !CMFormatDescriptionEqual($0, otherFormatDescription: fmt) }) ?? true {
            if let s = session { VTDecompressionSessionInvalidate(s) }
            let attrs = [kCVPixelBufferPixelFormatTypeKey: kCVPixelFormatType_32BGRA] as CFDictionary
            var s: VTDecompressionSession?
            let st = VTDecompressionSessionCreate(allocator: nil, formatDescription: fmt, decoderSpecification: nil,
                                                  imageBufferAttributes: attrs, outputCallback: nil, decompressionSessionOut: &s)
            guard st == noErr, let s else { log("viewer-test: VTDecompressionSessionCreate \(st)"); errors += 1; return }
            session = s
            format = fmt
        }
        let st = VTDecompressionSessionDecodeFrame(session!, sampleBuffer: sb, flags: [], infoFlagsOut: nil) { [self] status, _, image, _, _ in
            if status == noErr, let image {
                decoded += 1
                lastImage = image
                lastSize = (CVPixelBufferGetWidth(image), CVPixelBufferGetHeight(image))
            } else {
                errors += 1
            }
        }
        if st != noErr { errors += 1 }
    }

    func savePNG(_ path: String) -> Bool {
        guard let pb = lastImage else { return false }
        let ci = CIImage(cvPixelBuffer: pb)
        guard let cg = CIContext().createCGImage(ci, from: ci.extent),
              let dest = CGImageDestinationCreateWithURL(URL(fileURLWithPath: path) as CFURL, "public.png" as CFString, 1, nil)
        else { return false }
        CGImageDestinationAddImage(dest, cg, nil)
        return CGImageDestinationFinalize(dest)
    }
}
