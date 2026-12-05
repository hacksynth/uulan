import Foundation
import IOKit.pwr_mgt

/// While a viewer is connected the display must not sleep on idle: the person at the other end
/// is looking at it even when they don't touch anything, and a sleeping display drops out of
/// ScreenCaptureKit (the stream stops with "no display to capture"). Also keeps the Mac from
/// idle-sleeping and the screen saver / lock from starting. Released when the session ends.
final class DisplayAwake {
    private let lock = NSLock()
    private var id: IOPMAssertionID = 0
    private var held = false

    init(label: String) {
        var aid: IOPMAssertionID = 0
        let r = IOPMAssertionCreateWithName(
            kIOPMAssertionTypePreventUserIdleDisplaySleep as CFString,
            IOPMAssertionLevel(kIOPMAssertionLevelOn),
            "uulan: \(label)" as CFString, &aid)
        if r == kIOReturnSuccess {
            id = aid
            held = true
        } else {
            log("power: could not keep the display awake (IOPMAssertionCreateWithName \(r))")
        }
    }

    func release() {
        lock.lock()
        let wasHeld = held
        held = false
        lock.unlock()
        if wasHeld { IOPMAssertionRelease(id) }
    }

    deinit { release() }
}

/// Remote input is posted at the session event tap, which the HID system doesn't see: on its own
/// it neither resets the idle timer nor wakes a display that went to sleep. Declare it as user
/// activity (at most once a second, off the input path).
enum RemoteActivity {
    private static let lock = NSLock()
    private static var lastUs: UInt64 = 0
    private static var id: IOPMAssertionID = 0
    private static let queue = DispatchQueue(label: "uulan.power", qos: .userInitiated)

    static func poke() {
        let now = Clock.nowUs()
        lock.lock()
        if lastUs != 0 && now &- lastUs < 1_000_000 {
            lock.unlock()
            return
        }
        lastUs = now
        lock.unlock()
        queue.async {
            var aid = id   // reusing the id updates the same assertion instead of piling up new ones
            IOPMAssertionDeclareUserActivity("uulan: remote input" as CFString, kIOPMUserActiveLocal, &aid)
            id = aid
        }
    }
}
