import Foundation
import AVFoundation
import AudioToolbox
import CoreAudio
import ScreenCaptureKit
import CoreMedia
import AppKit
import ApplicationServices

func emit(_ object: [String: Any]) {
    if let data = try? JSONSerialization.data(withJSONObject: object, options: [.sortedKeys]), let string = String(data: data, encoding: .utf8) { print(string); fflush(stdout) }
}
func failure(_ message: String) -> NSError { NSError(domain: "Jesinia", code: 1, userInfo: [NSLocalizedDescriptionKey: message]) }
func monotonic() -> Double { AVAudioTime.seconds(forHostTime: mach_absolute_time()) }
// Unlike monotonic(), keeps counting while the system sleeps. Insertion expiry uses this clock.
func continuous() -> Double { AVAudioTime.seconds(forHostTime: mach_continuous_time()) }
// The difference of the two clocks grows by each sleep. `awake` is read last, so the offset was
// already in force at that instant.
struct ClockSample { let awake: Double; let sleepOffset: Double }
func clockSample() -> ClockSample { let slept = continuous(); let offset = slept - monotonic(); return ClockSample(awake: monotonic(), sleepOffset: offset) }
// A key event is stamped on the awake clock only. It converts when the release falls between a
// sample taken at the press and a later one taken while handling it, and no sleep fell between
// them. Callbacks can run late, so anything else is ambiguous and yields no instant, which means
// no automatic insertion.
func releaseOnContinuousClock(release: Double, press: ClockSample, handling: ClockSample) -> Double? {
    guard press.awake <= release, release <= handling.awake, abs(handling.sleepOffset - press.sleepOffset) < 0.1 else { return nil }
    return release + press.sleepOffset
}
func keyUpEvent(binding: String, timestamp: Double?, press: ClockSample, handling: ClockSample) -> [String: Any] {
    var up: [String: Any] = ["event": "up", "binding": binding, "released_at": timestamp ?? handling.awake]
    if let timestamp = timestamp, let released = releaseOnContinuousClock(release: timestamp, press: press, handling: handling) { up["released_continuous"] = released }
    return up
}
// The saved app's own answer about itself: whether it is in front and what it has focused.
struct TargetState { let frontmost: Bool; let token: String }
func targetState(_ values: [AnyObject]) throws -> TargetState {
    guard values.count == 2, CFGetTypeID(values[0]) == AXUIElementGetTypeID(), CFGetTypeID(values[1]) == CFBooleanGetTypeID() else { throw failure("Focused accessibility element unavailable; recognized text was retained") }
    return TargetState(frontmost: values[1] as! Bool, token: String(CFHash(values[0])))
}
// Both answers come from one request, so neither can go stale while the other is fetched.
func readTargetState(_ pid: pid_t) throws -> TargetState {
    var values: CFArray?
    let attributes = [kAXFocusedUIElementAttribute, kAXFrontmostAttribute] as CFArray
    guard AXUIElementCopyMultipleAttributeValues(AXUIElementCreateApplication(pid), attributes, AXCopyMultipleAttributeOptions(), &values) == .success, let values = values else { throw failure("Focused accessibility element unavailable; recognized text was retained") }
    return try targetState(values as [AnyObject])
}
// The one decision both delivery paths make immediately before writing.
func deliveryRefusal(expiresAt: Double?, token: String, state: TargetState, now: Double) -> String? {
    guard let expiresAt = expiresAt else { return "Key release time could not be verified; recognized text was retained" }
    guard state.frontmost else { return "Original app is no longer in front; recognized text was retained" }
    guard state.token == token else { return "Original focused element changed; recognized text was retained" }
    guard now <= expiresAt else { return "Too long after key release to insert safely; recognized text was retained" }
    return nil
}
// AppKit keeps its answer until the main run loop turns, so turn it first.
func isFrontmost(_ pid: pid_t) -> Bool {
    _ = RunLoop.main.run(mode: .default, before: Date())
    return NSWorkspace.shared.frontmostApplication?.processIdentifier == pid
}
// The app's reply can be out of date by the time it arrives, so the system is asked who is in front
// after it. Both lookups can be slow, so the clock is read last.
func checkDelivery(expiresAt: Double?, token: String, state: () throws -> TargetState, foreground: () throws -> Bool, now: () -> Double) throws {
    let reply = try state()
    let inFront = try foreground()
    let current = TargetState(frontmost: reply.frontmost && inFront, token: reply.token)
    if let refusal = deliveryRefusal(expiresAt: expiresAt, token: token, state: current, now: now()) { throw failure(refusal) }
}
func checkDelivery(expiresAt: Double?, pid: pid_t, token: String) throws {
    try checkDelivery(expiresAt: expiresAt, token: token, state: { try readTargetState(pid) }, foreground: { isFrontmost(pid) }, now: continuous)
}
// What the clipboard fallback replaces, answered by the saved element in one request.
// `focused` is nil when the element does not say.
struct FieldState { let value: String?; let selection: CFRange?; let focused: Bool? }
func accessibleText(_ value: AnyObject?) -> String? {
    (value as? String) ?? (value as? NSAttributedString)?.string
}
func accessibleBool(_ value: AnyObject) -> Bool? {
    CFGetTypeID(value) == CFBooleanGetTypeID() ? (value as! Bool) : nil
}
func fieldState(_ values: [AnyObject]) -> FieldState {
    guard values.count == 3 else { return FieldState(value: nil, selection: nil, focused: nil) }
    let value = accessibleText(values[0])
    var range = CFRange(); var selection: CFRange?
    if CFGetTypeID(values[1]) == AXValueGetTypeID(), AXValueGetValue(values[1] as! AXValue, .cfRange, &range) { selection = range }
    // An empty field may not report a selection.
    else if value?.isEmpty == true { selection = CFRange(location: 0, length: 0) }
    return FieldState(value: value, selection: selection, focused: accessibleBool(values[2]))
}
// Some custom editors expose text ranges but omit AXValue.
func verifiedRangeText(_ result: AnyObject?, length: Int) -> String? {
    guard let text = accessibleText(result), text.utf16.count == length else { return nil }
    return text
}
func parameterizedAttribute(_ element: AXUIElement, _ name: String, _ parameter: AnyObject) -> AnyObject? {
    var result: CFTypeRef?
    guard AXUIElementCopyParameterizedAttributeValue(element, name as CFString, parameter, &result) == .success else { return nil }
    return result
}
// Chromium contenteditable fields can expose their text through a field-scoped
// marker range even when the standard value or character count is unavailable.
func markerFieldText(_ element: AXUIElement) -> String? {
    guard let range = parameterizedAttribute(element, "AXTextMarkerRangeForUIElement", element) else { return nil }
    return accessibleText(parameterizedAttribute(element, "AXStringForTextMarkerRange", range))
}
func rangedFieldText(_ element: AXUIElement) -> String? {
    func attribute(_ name: String) -> AnyObject? {
        var result: CFTypeRef?
        guard AXUIElementCopyAttributeValue(element, name as CFString, &result) == .success else { return nil }
        return result
    }
    guard let count = attribute(kAXNumberOfCharactersAttribute) as? NSNumber,
          CFGetTypeID(count) != CFBooleanGetTypeID(),
          let length = Int(exactly: count), (0...1_000_000).contains(length) else { return nil }
    if length == 0 { return "" }
    var range = CFRange(location: 0, length: length)
    guard let axRange = AXValueCreate(.cfRange, &range) else { return nil }
    for name in [kAXStringForRangeParameterizedAttribute, kAXAttributedStringForRangeParameterizedAttribute] {
        if let text = verifiedRangeText(parameterizedAttribute(element, name, axRange), length: length) { return text }
    }
    return nil
}
func readAttributes(_ element: AXUIElement, _ attributes: [String]) -> [AnyObject] {
    var values: CFArray?
    let status = AXUIElementCopyMultipleAttributeValues(element, attributes as CFArray, AXCopyMultipleAttributeOptions(), &values)
    if status == .success, let reply = values as? [AnyObject], reply.count == attributes.count { return reply }
    return attributes.map { name in
        var result: CFTypeRef?
        guard AXUIElementCopyAttributeValue(element, name as CFString, &result) == .success, let result else { return kCFNull }
        return result
    }
}
func readFieldState(_ element: AXUIElement) -> FieldState {
    var reply = readAttributes(element, [kAXValueAttribute, kAXSelectedTextRangeAttribute, kAXFocusedAttribute, kAXRoleAttribute])
    let role = reply.removeLast() as? String
    if accessibleText(reply[0])?.isEmpty != false {
        let markerText = role == kAXTextAreaRole ? markerFieldText(element) : nil
        if let text = markerText ?? rangedFieldText(element) { reply[0] = text as NSString }
    }
    return fieldState(reply)
}
func isPasteEditor(role: String?, subrole: String?, enabled: Bool?, focused: Bool?, selectedTextWritable: @autoclosure () -> Bool = false) -> Bool {
    guard subrole != kAXSecureTextFieldSubrole, enabled != false, focused != false else { return false }
    return role == kAXTextFieldRole || role == kAXTextAreaRole || selectedTextWritable()
}
func checkPasteEditor(_ element: AXUIElement) throws {
    let attributes = readAttributes(element, [kAXRoleAttribute, kAXSubroleAttribute, kAXEnabledAttribute, kAXFocusedAttribute])
    func canReplaceSelection() -> Bool {
        var writable: DarwinBoolean = false
        return AXUIElementIsAttributeSettable(element, kAXSelectedTextAttribute as CFString, &writable) == .success
            && writable.boolValue
    }
    guard isPasteEditor(role: attributes[0] as? String, subrole: attributes[1] as? String,
                        enabled: accessibleBool(attributes[2]), focused: accessibleBool(attributes[3]),
                        selectedTextWritable: canReplaceSelection()) else {
        throw failure("Could not confirm an editable text field for paste; text retained")
    }
}
// The last check before editing. The app and the element cannot be read in one request, so
// they are read in turn: field, app, field, app. The second field read sees a change during the
// first app lookup. A wrong app is the worse harm, so the app and then the system answer last.
// The last field read and both answers must return promptly, or the field is too old to use. A
// selection change in the same app during that last lookup goes unseen.
let maximumFinalCheck = 0.1
func checkFieldDelivery(expiresAt: Double?, token: String, app: () throws -> TargetState, checkField: () throws -> Void, foreground: () -> Bool, now: () -> Double) throws {
    try checkField()
    _ = try app()
    let asked = now()
    try checkField()
    try checkDelivery(expiresAt: expiresAt, token: token, state: app, foreground: {
        let inFront = foreground()
        guard now() - asked <= maximumFinalCheck else { throw failure("Original app was too slow to verify before insertion; text retained") }
        return inFront
    }, now: now)
}
func comparableEditorText(_ text: String) -> String {
    text.replacingOccurrences(of: "\r\n", with: "\n")
        .replacingOccurrences(of: "\r", with: "\n")
        .replacingOccurrences(of: "[‘’]", with: "'", options: .regularExpression)
        .replacingOccurrences(of: "[“”]", with: "\"", options: .regularExpression)
}
// When the editor omits the caret, the whole value can still prove an addition:
// removing one contiguous occurrence of the dictation must recover the original.
func isContiguousAddition(original: String, updated: String, addition: String) -> Bool {
    let before = original.utf16
    let after = updated.utf16
    let insertedLength = addition.utf16.count
    guard insertedLength > 0, after.count - before.count == insertedLength else { return false }
    let prefix = zip(before, after).prefix { $0 == $1 }.count
    let suffix = zip(before.reversed(), after.reversed()).prefix { $0 == $1 }.count
    let firstPossibleStart = before.count - suffix
    guard firstPossibleStart <= prefix else { return false }
    let search = NSRange(location: firstPossibleStart, length: prefix - firstPossibleStart + insertedLength)
    return (updated as NSString).range(of: addition, options: .literal, range: search).location != NSNotFound
}
struct TextReplacement {
    let original: String
    let selection: CFRange?
    private let text: String
    private let expected: String?

    init?(field: FieldState, text: String) {
        guard let value = field.value else { return nil }
        self.original = value
        self.text = text
        let length = (value as NSString).length
        if let range = field.selection, range.location >= 0, range.length >= 0,
           range.location <= length, range.length <= length - range.location {
            selection = range
            expected = (value as NSString).replacingCharacters(in: NSRange(location: range.location, length: range.length), with: text)
        } else {
            selection = nil
            expected = nil
        }
    }

    func hasOriginalSelection(_ field: FieldState) -> Bool {
        guard let selection else { return true }
        return field.selection?.location == selection.location && field.selection?.length == selection.length
    }

    func isUnchanged(_ field: FieldState) -> Bool {
        field.focused != false && field.value?.utf16.elementsEqual(original.utf16) == true && hasOriginalSelection(field)
    }

    func checkOriginal(_ field: FieldState) throws {
        guard field.focused != false else { throw failure("Original focused element changed; recognized text was retained") }
        guard field.value?.utf16.elementsEqual(original.utf16) == true else { throw failure("Original target changed before insertion; text retained") }
        guard hasOriginalSelection(field) else { throw failure("Original selection changed or became unreadable before insertion; text retained") }
    }

    func isInserted(_ field: FieldState) -> Bool {
        guard let value = field.value else { return false }
        let before = comparableEditorText(original)
        let after = comparableEditorText(value)
        guard let expected, let selection else {
            return isContiguousAddition(original: before, updated: after, addition: comparableEditorText(text))
        }
        let wanted = comparableEditorText(expected)
        // Some editable documents expose the final paragraph boundary as a
        // newline in their text value. Require a change even when it is present.
        let exactMatch = after.utf16.elementsEqual(wanted.utf16)
        let matchesWithParagraphEnd = !wanted.hasSuffix("\n") && after.utf16.elementsEqual((wanted + "\n").utf16)
        guard exactMatch || matchesWithParagraphEnd else { return false }
        if !before.utf16.elementsEqual(after.utf16) && !before.utf16.elementsEqual(wanted.utf16) {
            return true
        }
        // Replacing a selection with identical text is observable only when the caret moves.
        return exactMatch && field.selection?.location == selection.location + text.utf16.count
            && field.selection?.length == 0 && !hasOriginalSelection(field)
    }
}
enum AccessibilityInsertion { case verified, useClipboard, uncertain }
func verifyAccessibilityInsertion(_ status: AXError, replacement: TextReplacement, read: () -> FieldState?, now: () -> Double, pause: () -> Void) -> AccessibilityInsertion {
    switch status {
    case .attributeUnsupported, .notImplemented, .illegalArgument:
        return .useClipboard
    default:
        break
    }
    // Some editors acknowledge AXSelectedText without applying it. Allow a short
    // settling interval and retry only if every read still shows the original selection and text.
    let deadline = now() + 0.25
    var unchanged = true
    repeat {
        guard let field = read(), field.focused != false else { return .uncertain }
        if replacement.isInserted(field) { return .verified }
        if !replacement.isUnchanged(field) { unchanged = false }
        if now() >= deadline { break }
        pause()
    } while true
    return status == .success && unchanged ? .useClipboard : .uncertain
}
func readInsertionField(_ element: AXUIElement, pid: pid_t, token: String) -> FieldState? {
    guard let current = try? focused(pid), String(CFHash(current)) == token else { return nil }
    return readFieldState(element)
}
func stringProperty(_ device: AudioDeviceID, _ selector: AudioObjectPropertySelector) -> String {
    readStringProperty(device, selector).value ?? ""
}
func readStringProperty(_ device: AudioDeviceID, _ selector: AudioObjectPropertySelector) -> (value: String?, status: OSStatus) {
    var address = AudioObjectPropertyAddress(mSelector: selector, mScope: kAudioObjectPropertyScopeGlobal, mElement: kAudioObjectPropertyElementMain)
    var result: CFString = "" as CFString; var size = UInt32(MemoryLayout<CFString>.size)
    let status = AudioObjectGetPropertyData(device, &address, 0, nil, &size, &result)
    return (status == noErr ? result as String : nil, status)
}
func inputDevices() throws -> [[String: Any]] {
    var address = AudioObjectPropertyAddress(mSelector: kAudioHardwarePropertyDevices, mScope: kAudioObjectPropertyScopeGlobal, mElement: kAudioObjectPropertyElementMain)
    var size: UInt32 = 0
    guard AudioObjectGetPropertyDataSize(AudioObjectID(kAudioObjectSystemObject), &address, 0, nil, &size) == noErr else { throw failure("Cannot enumerate Core Audio devices") }
    var ids = [AudioDeviceID](repeating: 0, count: Int(size) / MemoryLayout<AudioDeviceID>.size)
    guard AudioObjectGetPropertyData(AudioObjectID(kAudioObjectSystemObject), &address, 0, nil, &size, &ids) == noErr else { throw failure("Cannot read Core Audio devices") }
    var def = AudioDeviceID(0); var defSize = UInt32(MemoryLayout<AudioDeviceID>.size)
    var da = AudioObjectPropertyAddress(mSelector: kAudioHardwarePropertyDefaultInputDevice, mScope: kAudioObjectPropertyScopeGlobal, mElement: kAudioObjectPropertyElementMain)
    AudioObjectGetPropertyData(AudioObjectID(kAudioObjectSystemObject), &da, 0, nil, &defSize, &def)
    var result: [[String: Any]] = []
    for id in ids {
        var a = AudioObjectPropertyAddress(mSelector: kAudioDevicePropertyStreams, mScope: kAudioDevicePropertyScopeInput, mElement: kAudioObjectPropertyElementMain); var count: UInt32 = 0
        guard AudioObjectGetPropertyDataSize(id, &a, 0, nil, &count) == noErr, count > 0 else { continue }
        result.append(["device_id": id, "uid": stringProperty(id, kAudioDevicePropertyDeviceUID), "name": stringProperty(id, kAudioObjectPropertyName), "is_default": id == def])
    }
    return result
}
func focused(_ pid: pid_t) throws -> AXUIElement {
    let app = AXUIElementCreateApplication(pid); var value: CFTypeRef?
    guard AXUIElementCopyAttributeValue(app, kAXFocusedUIElementAttribute as CFString, &value) == .success, let value = value, CFGetTypeID(value) == AXUIElementGetTypeID() else { throw failure("Focused accessibility element unavailable") }
    return unsafeBitCast(value, to: AXUIElement.self)
}
func target(bundle requestedBundle:String? = nil) throws -> [String: Any] {
    guard AXIsProcessTrusted() else { throw failure("Accessibility permission is required; no prompt was requested") }
    let application:NSRunningApplication?
    if let requestedBundle=requestedBundle {application=NSWorkspace.shared.runningApplications.first(where:{$0.bundleIdentifier==requestedBundle})}else{application=NSWorkspace.shared.frontmostApplication}
    guard let app=application,let bundle=app.bundleIdentifier else {throw failure("No identifiable target application") }
    let element = try focused(app.processIdentifier)
    return ["bundle_id": bundle, "process_id": app.processIdentifier, "element_token": String(CFHash(element))]
}
func insert(_ options: [String: Any]) throws -> [String:Any] {
    guard AXIsProcessTrusted(), let pid = options["process_id"] as? Int32, let bundle = options["bundle_id"] as? String, let token = options["element_token"] as? String, let text = options["text"] as? String else { throw failure("Insertion needs accessibility permission, saved target, and text") }
    guard NSRunningApplication(processIdentifier: pid)?.bundleIdentifier == bundle else { throw failure("Original target process is no longer available") }
    let element = try focused(pid)
    guard String(CFHash(element)) == token else { throw failure("Original focused element changed; recognized text was retained") }
    let expiresAt = options["expires_at"] as? Double
    try checkDelivery(expiresAt: expiresAt, pid: pid, token: token)
    func paste(_ replacement: TextReplacement?) throws -> [String: Any] {
        guard let directory = options["clipboard_recovery_directory"] as? String else {
            throw failure("Clipboard recovery is not configured; text retained")
        }
        return try clipboardInsert(element: element, pid: pid, token: token, expiresAt: expiresAt, text: text,
                                   replacement: replacement, directory: URL(fileURLWithPath: directory))
    }
    let snapshot = TextReplacement(field: readFieldState(element), text: text)
    guard let replacement = snapshot, replacement.selection != nil else {
        // Use standard paste when the editor does not expose enough state for a direct edit.
        return try paste(snapshot)
    }
    try checkFieldDelivery(expiresAt: expiresAt, token: token, app: { try readTargetState(pid) },
                           checkField: { try replacement.checkOriginal(readFieldState(element)) },
                           foreground: { isFrontmost(pid) }, now: continuous)
    let status = AXUIElementSetAttributeValue(element, kAXSelectedTextAttribute as CFString, text as CFString)
    switch verifyAccessibilityInsertion(status, replacement: replacement,
                                        read: { readInsertionField(element, pid: pid, token: token) },
                                        now: continuous, pause: { usleep(20_000) }) {
    case .verified:
        return ["inserted": true, "method": "accessibility", "verification": "value_readback"]
    case .uncertain:
        throw failure("Direct insertion could not be verified; text retained. Inspect the original app before retrying")
    case .useClipboard:
        return try paste(replacement)
    }
}

private enum CaptureWriterError: Error {
    case timestampJump, formatChanged, formatLimit, storageLimit
}

// CAF is the raw container. Bound its PCM payload to what also fits in classic
// RIFF/WAV, allowing room for headers and metadata without relying on RF64.
struct CaptureFormatLimit {
    static let payloadBytes = Int64(UInt32.max) - 64 * 1024
    let frames: Int64
    let warningFrames: Int64

    init(bytesPerFrame: Int64, sampleRate: Double, payloadBytes: Int64 = Self.payloadBytes) {
        frames = payloadBytes / bytesPerFrame
        warningFrames = max(0, frames - Int64(sampleRate * 60))
    }
}

private func captureFrameDelta(host: Double, first: Double, rate: Double, timeline: Int64) -> Double {
    (host - first) * rate - Double(timeline)
}

final class CaptureSpace {
    static let warningBytes: Int64 = 512 * 1024 * 1024
    static let reserveBytes: Int64 = 128 * 1024 * 1024
    private let lock = NSLock()
    private var available: Int64 = 0
    private var stopReason: String?
    private let readAvailable: () -> Int64?

    init(readAvailable: @escaping () -> Int64?) { self.readAvailable = readAvailable }

    static func available(at directory: URL) -> Int64? {
        var stats = statfs()
        guard statfs(directory.path, &stats) == 0 else { return nil }
        let (bytes, overflow) = UInt64(stats.f_bavail).multipliedReportingOverflow(by: UInt64(stats.f_bsize))
        return overflow ? Int64.max : Int64(clamping: bytes)
    }

    func sample() -> (available: Int64, stop: String?) {
        lock.lock(); defer { lock.unlock() }
        if stopReason == nil {
            if let value = readAvailable() {
                available = value
                if available <= Self.reserveBytes { stopReason = "low_disk" }
            } else {
                stopReason = "disk_check_failed"
            }
        }
        return (available, stopReason)
    }

    // Account for both writers between filesystem samples, including gap padding.
    func reserve(_ bytes: Int64) -> Bool {
        lock.lock(); defer { lock.unlock() }
        guard stopReason == nil else { return false }
        guard bytes < available - Self.reserveBytes else { stopReason = "low_disk"; return false }
        available -= bytes
        return true
    }

    func reason() -> String? { lock.lock(); defer { lock.unlock() }; return stopReason }

    func check(_ issues: CaptureHealth) -> String? {
        let storage = sample()
        if storage.stop == "disk_check_failed" {
            issues.issue("disk_check_failed", message: "Could not measure free capture space")
        } else if storage.available <= Self.warningBytes || storage.stop == "low_disk" {
            issues.issue("low_disk", message: "Capture volume is running low on space",
                         details: ["available_bytes": storage.available, "reserve_bytes": Self.reserveBytes])
        }
        return storage.stop
    }
}

final class CaptureHealth {
    private let lock = NSLock()
    private var issues: [[String: Any]] = []
    private var keys: Set<String> = []
    private let send: ([String: Any]) -> Void

    init(send: @escaping ([String: Any]) -> Void = emit) { self.send = send }

    func issue(_ code: String, source: String? = nil, message: String, details: [String: Any] = [:]) {
        lock.lock(); defer { lock.unlock() }
        guard keys.insert((source ?? "session") + ":" + code).inserted else { return }
        var event = details
        event["event"] = "capture_health"; event["code"] = code; event["message"] = message
        if let source = source { event["source"] = source }
        issues.append(event)
        send(event)
    }

    func report() -> [[String: Any]] { lock.lock(); defer { lock.unlock() }; return issues }
}

// Callback bookkeeping is locked; audio and report state are confined to the writer queue.
final class TrackWriter: @unchecked Sendable {
    let source: String; let path: URL; let origin: Double
    private let queue: DispatchQueue; private let lock = NSLock(); private var pending = 0
    private var healthyFrames: Int64 = 0; private var lastCallback: Double = 0; private var latestPeak:Float = 0; private var healthRate:Double = 0
    private var file: AVAudioFile?; private var first: Double?; private var anchored = false; private var undatedAudio = false; private var rate: Double = 0
    private var written: Int64 = 0; private var timeline: Int64 = 0; private var dropped = 0; private var gaps: [[String: Any]] = []; private var errors: [String] = []; private var failed=false; private var peak: Float = 0
    private var gapCount = 0
    private var paddedFrames: Int64 = 0
    private var accepting = true
    private var terminalCode: String?
    private var opened = false
    private var queuedReports = 0
    private let space: CaptureSpace?
    private let issues: CaptureHealth
    private let payloadBytes: Int64
    // Dictation only. `spans` and `cutoff` are guarded by `lock`; `placed` and `format` belong to `queue`.
    private let dictation: Bool; private var spans: [(start: Double, end: Double)] = []; private var cutoff: Double?
    private var placed: [(position: Int64, frames: Int64, start: Double?)] = []; private var format: AVAudioFormat?
    init(source: String, directory: URL, origin: Double, dictation: Bool = false,
         space: CaptureSpace? = nil, issues: CaptureHealth = CaptureHealth(),
         payloadBytes: Int64 = CaptureFormatLimit.payloadBytes) {
        self.source = source; self.path = directory.appendingPathComponent(source + "-raw.caf")
        self.origin = origin; self.dictation = dictation; self.queue = DispatchQueue(label: "jesinia.writer." + source)
        self.space = space; self.issues = issues; self.payloadBytes = payloadBytes
    }
    // A nil host time means the buffer carried none: it proves no coverage. A dictation appends it in order and
    // never discards it, because arrival time cannot tell whether it was captured before the release.
    func enqueue(_ buffer: AVAudioPCMBuffer, hostSeconds captured: Double?) {
        // An empty buffer holds no audio, so it must not count toward dictation coverage.
        guard buffer.frameLength > 0 else { return }
        let arrival = monotonic()
        let captured = captured.flatMap { $0.isFinite ? $0 : nil }
        let hostSeconds = captured ?? arrival
        lock.lock()
        guard accepting else { lock.unlock(); return }
        if let cutoff = cutoff, let start = captured, start >= cutoff { spans.append((start, start)); lock.unlock(); return }
        if dictation, let start = captured { spans.append((start, start + Double(buffer.frameLength) / buffer.format.sampleRate)) }
        if pending >= 32 { dropped += 1; lock.unlock(); return }; pending += 1; lock.unlock()
        queue.async { [self] in
            defer { lock.lock(); pending -= 1; lock.unlock() }
            do {
                if failed{return}
                if !dictation || file == nil {
                    guard abs(hostSeconds - arrival) <= (dictation ? 30 : 5) else { throw CaptureWriterError.timestampJump }
                }
                if file == nil {
                    lock.lock(); opened = true; lock.unlock()
                    file = try AVAudioFile(forWriting: path, settings: buffer.format.settings, commonFormat: buffer.format.commonFormat, interleaved: buffer.format.isInterleaved)
                    rate = buffer.format.sampleRate
                    first = hostSeconds
                }
                // Untimed buffers that came first leave the timeline unanchored until a timed one arrives.
                if dictation && !anchored && captured != nil { first = hostSeconds - Double(timeline) / rate; anchored = true }
                guard let first = first, let file = file else { return }
                let processing = file.processingFormat
                guard buffer.format.sampleRate == rate, buffer.format.channelCount == processing.channelCount,
                      buffer.format.commonFormat == processing.commonFormat,
                      buffer.format.isInterleaved == processing.isInterleaved else { throw CaptureWriterError.formatChanged }
                let asbd = file.fileFormat.streamDescription.pointee
                let bytesPerFrame = Int64(asbd.mBytesPerFrame) * (file.fileFormat.isInterleaved ? 1 : Int64(asbd.mChannelsPerFrame))
                guard bytesPerFrame > 0, rate.isFinite, rate > 0, rate <= 384_000 else { throw CaptureWriterError.formatChanged }
                let deltaFrames = captured == nil ? 0 : captureFrameDelta(host: hostSeconds, first: first, rate: rate, timeline: timeline)
                // Bound individual gaps. A discontinuity beyond this bound ends this source at its verified prefix.
                guard abs(deltaFrames) <= rate * 2 || (dictation && undatedAudio && deltaFrames < 0) else {
                    throw CaptureWriterError.timestampJump
                }
                let delta = Int64(max(-rate * 2, deltaFrames))
                let padding = delta > Int64(rate * 0.1) ? delta : 0
                let newFrames = padding + Int64(buffer.frameLength)
                let writeBytes = newFrames * bytesPerFrame
                guard writeBytes <= 32 * 1024 * 1024 else { throw CaptureWriterError.formatChanged }
                if delta < -Int64(rate * 0.1) && !undatedAudio {
                    note("out_of_order", "Out-of-order native audio buffer rejected")
                    return
                }
                let limit = CaptureFormatLimit(bytesPerFrame: bytesPerFrame, sampleRate: rate, payloadBytes: payloadBytes)
                if timeline + newFrames >= limit.warningFrames {
                    issues.issue("format_limit_approaching", source: source, message: "Source is approaching the WAV-compatible PCM limit",
                                 details: ["remaining_frames": max(0, limit.frames - timeline), "sample_rate": rate])
                }
                guard newFrames <= limit.frames - timeline else { throw CaptureWriterError.formatLimit }
                guard space?.reserve(writeBytes) != false else { throw CaptureWriterError.storageLimit }
                if padding > 0 {
                    gapCount += 1
                    if gaps.count < 256 || dictation { gaps.append(["startFrame": timeline, "frames": padding, "reason": "capture_timestamp_gap"]) }
                    var missing = delta
                    while missing > 0 { let count = AVAudioFrameCount(min(missing, 4096)); guard let silence = AVAudioPCMBuffer(pcmFormat: buffer.format, frameCapacity: count) else { throw failure("Cannot allocate gap buffer") }; silence.frameLength = count; for audio in UnsafeMutableAudioBufferListPointer(silence.mutableAudioBufferList) { if let data = audio.mData { memset(data, 0, Int(audio.mDataByteSize)) } }; try file.write(from: silence); missing -= Int64(count); timeline += Int64(count); paddedFrames += Int64(count) }
                }
                var bufferPeak:Float=0
                let count=Int(buffer.frameLength);let channels=Int(buffer.format.channelCount)
                for channel in 0..<channels { for frame in 0..<count {
                    let bank=buffer.format.isInterleaved ? 0:channel;let index=buffer.format.isInterleaved ? frame*channels+channel:frame
                    let sample:Float
                    if let data=buffer.floatChannelData {sample=data[bank][index]}else if let data=buffer.int16ChannelData {sample=Float(data[bank][index])/32768}else if let data=buffer.int32ChannelData {sample=Float(data[bank][index])/2147483648}else{sample=0}
                    if sample.isFinite{bufferPeak=max(bufferPeak,abs(sample))}
                }}
                peak=max(peak,bufferPeak)
                try file.write(from: buffer)
                if captured == nil {
                    undatedAudio = true
                    if !dictation { note("missing_timestamp", "Source audio has no capture timestamp; alignment is unknown") }
                }
                if dictation { format = buffer.format }
                if written == 0 {
                    emit(["event": "first_buffer", "source": source, "start_offset_ms": undatedAudio ? NSNull() : max(0, Int((first-origin)*1000)) as Any, "sample_rate": rate])
                }
                if dictation { placed.append((timeline, Int64(buffer.frameLength), captured)) }
                written += Int64(buffer.frameLength); timeline += Int64(buffer.frameLength); lock.lock(); healthyFrames=written; lastCallback=monotonic();latestPeak=bufferPeak;healthRate=rate; lock.unlock()
            } catch {
                failed = true
                switch error {
                case CaptureWriterError.timestampJump: terminate("timestamp_jump", "Implausible source timestamp jump; retained audio before the jump")
                case CaptureWriterError.formatChanged: terminate("format_changed", "Source audio format changed; retained original format audio")
                case CaptureWriterError.formatLimit: terminate("format_limit", "Source reached the WAV-compatible PCM limit")
                case CaptureWriterError.storageLimit: terminate("storage_limit", "Source stopped writing to preserve finalization space")
                default: terminate("write_failed", error.localizedDescription)
                }
            }
        }
    }
    // With `keepWriting`, audio that arrives later is still saved on the failed track.
    func markFailure(_ reason: String, keepWriting: Bool = false, code: String = "source_failed", details: [String: Any] = [:]) {
        if !keepWriting {
            if !seal(code, reporting: true) { return }
        } else { lock.lock(); queuedReports += 1; lock.unlock() }
        var context = details
        context["elapsed_ms"] = Int((monotonic() - origin) * 1000)
        context["frames_at_failure"] = snapshot().frames
        let eventDetails = context
        queue.async { [self] in
            if !keepWriting { failed = true }
            note(code, reason, details: eventDetails)
            lock.lock(); queuedReports -= 1; lock.unlock()
        }
    }
    private func note(_ code: String, _ message: String, details: [String: Any] = [:]) {
        if !errors.contains(message) && errors.count < 32 { errors.append(message) }
        issues.issue(code, source: source, message: message, details: details)
    }
    private func terminate(_ code: String, _ message: String) {
        _ = seal(code)
        note(code, message)
    }
    @discardableResult
    func seal(_ code: String? = nil, reporting: Bool = false) -> Bool {
        lock.lock(); defer { lock.unlock() }
        if terminalCode != nil || (code != nil && !accepting && code == "disconnected") { return false }
        accepting = false
        terminalCode = code
        if reporting { queuedReports += 1 }
        return true
    }
    func snapshot() -> (frames: Int64, lastWrite: Double, terminal: String?) {
        lock.lock(); defer { lock.unlock() }
        return (healthyFrames, lastCallback, terminalCode)
    }
    // Nil while a write or a failure report may still run. `pending` rises in the same critical section that
    // checks `accepting`, before the write is queued, so syncing the queue would not prove this.
    // True means this writer never touched its path and never can.
    func neverOpened() -> Bool? {
        lock.lock(); defer { lock.unlock() }
        if accepting || pending > 0 || queuedReports > 0 { return nil }
        return !opened
    }
    // Lets the self-test leave a write queued.
    func holdWrites() -> () -> Void { queue.suspend(); return { [queue] in queue.resume() } }
    func isAccepting() -> Bool { lock.lock(); defer { lock.unlock() }; return accepting }
    func health(at now: Double) -> [String: Any] {
        lock.lock(); defer { lock.unlock() }
        return ["peak_amplitude": latestPeak, "sample_rate": healthRate, "written_frames": healthyFrames,
                "seconds_since_buffer": lastCallback > 0 ? now-lastCallback : NSNull(),
                "first_buffer_ready": healthyFrames > 0, "is_receiving": accepting && healthyFrames > 0 && now-lastCallback < 3,
                "terminal_code": terminalCode as Any? ?? NSNull()]
    }
    // Whether valid capture times have reached the dictation cutoff.
    func reached(_ end: Double) -> Bool { lock.lock(); defer { lock.unlock() }; return spans.contains { $0.end >= end } }
    // Ends a dictation track at `end`. Audio from there on is neither coverage nor kept.
    // Coverage is judged on capture times alone: file positions drift when buffers overlap.
    func cut(at end: Double) {
        lock.lock(); cutoff = end; let timed = spans.filter { $0.start < end }.sorted { $0.start < $1.start }; lock.unlock()
        var covered = timed.first?.start; var interrupted = false
        for span in timed { if let reached = covered { interrupted = interrupted || span.start - reached > 0.1; covered = max(reached, min(span.end, end)) } }
        if interrupted || covered.map({ end - $0 > 0.1 }) ?? true { markFailure("Microphone audio does not continuously reach the key release; capture coverage unproven", keepWriting: true) }
    }
    // Audio timed after the release may already be on disk, so rewrite the track without it.
    // Overlapping buffers can leave such audio before later kept audio, so each buffer is cut separately.
    private func trim(savedLength: Int64) throws {
        lock.lock(); let end = cutoff; lock.unlock()
        guard let end = end, let format = format else { return }
        if placed.contains(where: { $0.start == nil }) { errors.append("Microphone buffers lacked capture timestamps; capture coverage unproven") }
        var keep: Int64 = 0; var cuts: [(from: Int64, to: Int64)] = []
        for buffer in placed {
            let frames: Int64
            if let start = buffer.start { frames = Int64(min(Double(buffer.frames), max(0, (end - start) * rate))) } else { frames = buffer.frames }
            if frames > 0 { keep = max(keep, buffer.position + frames) }
            if frames < buffer.frames { cuts.append((buffer.position + frames, buffer.position + buffer.frames)) }
        }
        cuts = cuts.filter { $0.from < keep }
        func removed(before position: Int64) -> Int64 { cuts.reduce(0) { $0 + max(0, min($1.to, position) - $1.from) } }
        let total = keep - removed(before: keep)
        // A write that fell short or failed partway shifts later audio, so positions no longer locate the cutoff.
        // A short track with nothing to trim can still be reported with unknown alignment.
        guard savedLength == timeline || (savedLength < timeline && total == timeline) else { throw failure("Saved audio does not match captured audio; cannot remove audio after release") }
        guard total < timeline else { return }
        let temporary = path.deletingPathExtension().appendingPathExtension("trim.caf")
        try autoreleasepool {
            let input = try AVAudioFile(forReading: path, commonFormat: format.commonFormat, interleaved: format.isInterleaved)
            let output = try AVAudioFile(forWriting: temporary, settings: format.settings, commonFormat: format.commonFormat, interleaved: format.isInterleaved)
            guard let chunk = AVAudioPCMBuffer(pcmFormat: input.processingFormat, frameCapacity: 4096) else { throw failure("Cannot allocate trim buffer") }
            var cursor: Int64 = 0
            for cut in cuts + [(from: keep, to: keep)] {
                if cut.from > cursor { input.framePosition = cursor }
                while cursor < cut.from { try input.read(into: chunk, frameCount: AVAudioFrameCount(min(cut.from - cursor, 4096))); guard chunk.frameLength > 0 else { throw failure("Captured audio is shorter than expected") }; try output.write(from: chunk); cursor += Int64(chunk.frameLength) }
                cursor = cut.to
            }
        }
        // A short write can close without an error, so count what reached the file.
        guard try AVAudioFile(forReading: temporary).length == total else { throw failure("Trimmed audio is incomplete") }
        guard rename(temporary.path, path.path) == 0 else { throw failure("Cannot replace trimmed audio") }
        var silence: Int64 = 0
        gaps = gaps.compactMap { gap in
            guard let start = gap["startFrame"] as? Int64, let frames = gap["frames"] as? Int64, start < keep else { return nil }
            var moved = gap; moved["startFrame"] = start - removed(before: start); silence += frames; return moved
        }
        timeline = total; written = total - silence
    }
    // Throws when audio from after the release cannot be removed: the capture then fails and is kept for recovery.
    func report() throws -> [String: Any] {
        var readable = false
        let short = try queue.sync {
            file = nil
            guard first != nil else { return false }
            let savedLength: Int64
            do { savedLength = try AVAudioFile(forReading: path).length }
            catch {
                if dictation { throw error }
                note("unreadable_audio", "Saved source could not be opened")
                return true
            }
            let short = savedLength < timeline
            if dictation { try trim(savedLength: savedLength) }
            if short {
                note("short_write", "Saved audio is shorter than captured audio")
                if !dictation {
                    timeline = savedLength
                    // Most of the last write may have been padding. Do not assert
                    // coverage when the saved frame sequence could not be verified.
                    written = max(0, savedLength - paddedFrames)
                }
            }
            readable = (dictation ? timeline : savedLength) > 0 && written > 0
            return short
        }
        lock.lock(); let drops = dropped; let lastWrite = lastCallback; let release = cutoff; let terminal = terminalCode; lock.unlock()
        // Undated or missing audio moves later samples by an unknown amount, so the track cannot be placed in the recording.
        var result: [String: Any] = ["startOffsetMs": (undatedAudio || short || written == 0 ? nil : first).map { max(0, Int(($0-origin)*1000)) } as Any? ?? NSNull(), "sampleRate": rate, "writtenFrameCount": written, "timelineFrameCount": timeline, "droppedBuffers": drops, "gaps": gaps, "gapCount": gapCount, "errors": errors, "peakAmplitude": peak, "firstBufferReceived": written > 0, "readable": readable, "terminal_code": terminal as Any? ?? NSNull()]
        if let release = release {
            if lastWrite > 0 { result["lastBufferWriteRelativeToCutoffSeconds"] = lastWrite - release }
            result["reportRelativeToCutoffSeconds"] = monotonic() - release
        }
        return result
    }
}
func copyBuffer(_ original: AVAudioPCMBuffer) -> AVAudioPCMBuffer? {
    guard let copy = AVAudioPCMBuffer(pcmFormat: original.format, frameCapacity: original.frameLength) else { return nil }; copy.frameLength = original.frameLength
    let dst = UnsafeMutableAudioBufferListPointer(copy.mutableAudioBufferList); let src = UnsafeMutableAudioBufferListPointer(original.mutableAudioBufferList)
    for i in 0..<min(dst.count, src.count) { if let d = dst[i].mData, let s = src[i].mData { memcpy(d,s,Int(min(dst[i].mDataByteSize,src[i].mDataByteSize))) } }; return copy
}
final class SystemOutput: NSObject, SCStreamOutput, SCStreamDelegate {
    let writer: TrackWriter
    init(_ writer: TrackWriter) { self.writer = writer }
    func stream(_ stream: SCStream, didOutputSampleBuffer sample: CMSampleBuffer, of type: SCStreamOutputType) {
        guard type == .audio, writer.isAccepting(), CMSampleBufferDataIsReady(sample), let description = CMSampleBufferGetFormatDescription(sample), let asbd = CMAudioFormatDescriptionGetStreamBasicDescription(description), let format = AVAudioFormat(streamDescription: asbd), let pcm = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: AVAudioFrameCount(CMSampleBufferGetNumSamples(sample))) else { return }
        pcm.frameLength = pcm.frameCapacity
        guard CMSampleBufferCopyPCMDataIntoAudioBufferList(sample, at: 0, frameCount: Int32(pcm.frameLength), into: pcm.mutableAudioBufferList) == noErr else { return }
        let timestamp = CMSampleBufferGetPresentationTimeStamp(sample).seconds
        writer.enqueue(pcm, hostSeconds: timestamp.isFinite ? timestamp : nil)
    }
    func stream(_ stream: SCStream, didStopWithError error: Error) { writer.markFailure(error.localizedDescription, code: "disconnected") }
}
final class StopFlag: @unchecked Sendable {
    private let lock = NSLock(); private var request: (time: Double, reason: String)?
    // The first stop wins. `at` is the key release time when the caller has one.
    func stop(at: Double? = nil, reason: String = "user_stop") {
        lock.lock(); if request == nil { request = (at ?? monotonic(), reason) }; lock.unlock()
    }
    func requested() -> (time: Double, reason: String)? { lock.lock(); defer {lock.unlock()};return request }
}
// Keeps a dictation's tap running until its audio reaches the cutoff, for at most a second.
// Meetings have no cutoff and finish at once.
func finishCapture(_ writer: TrackWriter, cutoff: Double?) async throws {
    guard let cutoff = cutoff else { return }
    let deadline = monotonic() + 1
    while !writer.reached(cutoff) && monotonic() < deadline { try await Task.sleep(nanoseconds: 10_000_000) }
    writer.cut(at: cutoff)
}
// What Core Audio reports about the input side of one device. The output route and the
// device name play no part.
struct InputTraits { let transport: UInt32?; let channels: Int? }
func inputTraits(_ device: AudioDeviceID) -> InputTraits {
    var address = AudioObjectPropertyAddress(mSelector: kAudioDevicePropertyTransportType, mScope: kAudioObjectPropertyScopeGlobal, mElement: kAudioObjectPropertyElementMain)
    var transport: UInt32 = 0; var size = UInt32(MemoryLayout<UInt32>.size)
    let transportStatus = AudioObjectGetPropertyData(device, &address, 0, nil, &size, &transport)
    var configuration = AudioObjectPropertyAddress(mSelector: kAudioDevicePropertyStreamConfiguration, mScope: kAudioDevicePropertyScopeInput, mElement: kAudioObjectPropertyElementMain)
    var channels: Int?
    var length: UInt32 = 0
    if AudioObjectGetPropertyDataSize(device, &configuration, 0, nil, &length) == noErr, length >= UInt32(MemoryLayout<AudioBufferList>.size) {
        let data = UnsafeMutableRawPointer.allocate(byteCount: Int(length), alignment: MemoryLayout<AudioBufferList>.alignment)
        defer { data.deallocate() }
        if AudioObjectGetPropertyData(device, &configuration, 0, nil, &length, data) == noErr {
            let list = UnsafeMutableAudioBufferListPointer(data.assumingMemoryBound(to: AudioBufferList.self))
            channels = list.reduce(0) { $0 + Int($1.mNumberChannels) }
        }
    }
    return InputTraits(transport: transportStatus == noErr ? transport : nil, channels: channels)
}
// Only a meeting's mono Bluetooth input skips AVAudioEngine. Anything unreadable keeps the engine.
func usesDirectSession(meeting: Bool, traits: InputTraits) -> Bool {
    meeting && traits.channels == 1
        && (traits.transport == kAudioDeviceTransportTypeBluetooth || traits.transport == kAudioDeviceTransportTypeBluetoothLE)
}

// The one format a direct Bluetooth meeting session requests and accepts.
let bluetoothSessionSettings: [String: Any] = [
    AVFormatIDKey: kAudioFormatLinearPCM, AVSampleRateKey: 48_000.0, AVNumberOfChannelsKey: 1,
    AVLinearPCMBitDepthKey: 32, AVLinearPCMIsFloatKey: true, AVLinearPCMIsBigEndianKey: false,
    AVLinearPCMIsNonInterleaved: false,
]
func isBluetoothSessionFormat(_ format: AudioStreamBasicDescription) -> Bool {
    let flags = format.mFormatFlags
    return format.mFormatID == kAudioFormatLinearPCM && format.mSampleRate == 48_000
        && format.mChannelsPerFrame == 1 && format.mBitsPerChannel == 32
        && format.mBytesPerFrame == 4 && format.mFramesPerPacket == 1
        && flags & kAudioFormatFlagIsFloat != 0 && flags & kAudioFormatFlagIsBigEndian == 0
        && flags & kAudioFormatFlagIsNonInterleaved == 0
}
// Hands one session buffer to the writer. With `requiredUID`, nothing is written unless the
// buffer came from that device in the requested format.
func deliverSessionSample(_ sample: CMSampleBuffer, deliveredUID: String?, requiredUID: String?,
                          hostSeconds: Double?, writer: TrackWriter) {
    guard writer.isAccepting(), CMSampleBufferDataIsReady(sample), CMSampleBufferGetNumSamples(sample) > 0,
          let description = CMSampleBufferGetFormatDescription(sample),
          let asbd = CMAudioFormatDescriptionGetStreamBasicDescription(description) else { return }
    if let requiredUID {
        var details: [String: Any] = ["backend": "av_capture_session"]
        guard deliveredUID == requiredUID else {
            details["trigger"] = "delivered_device_mismatch"
            details["requested_microphone_uid"] = requiredUID
            details["observed_microphone_uid"] = deliveredUID as Any? ?? NSNull()
            writer.markFailure("Microphone buffers came from a device other than the selected input",
                               code: "disconnected", details: details)
            return
        }
        let delivered = asbd.pointee
        guard isBluetoothSessionFormat(delivered) else {
            details["trigger"] = "delivered_format_rejected"
            details["delivered_sample_rate"] = delivered.mSampleRate
            details["delivered_channels"] = delivered.mChannelsPerFrame
            details["delivered_format_id"] = delivered.mFormatID
            details["delivered_format_flags"] = delivered.mFormatFlags
            details["delivered_bits_per_channel"] = delivered.mBitsPerChannel
            writer.markFailure("Microphone delivered a format other than the requested 48 kHz mono PCM",
                               code: "format_changed", details: details)
            return
        }
    }
    guard let format = AVAudioFormat(streamDescription: asbd),
          let pcm = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: AVAudioFrameCount(CMSampleBufferGetNumSamples(sample))) else { return }
    pcm.frameLength = pcm.frameCapacity
    guard CMSampleBufferCopyPCMDataIntoAudioBufferList(sample, at: 0, frameCount: Int32(pcm.frameLength), into: pcm.mutableAudioBufferList) == noErr else { return }
    writer.enqueue(pcm, hostSeconds: hostSeconds)
}

protocol SessionMicrophone: AnyObject {
    func start() throws
    func stop()
    // `uid` is nil once the session stops running or its device disconnects.
    func route() -> (uid: String?, details: [String: Any])
}

final class CaptureSessionMicrophone: NSObject, AVCaptureAudioDataOutputSampleBufferDelegate, SessionMicrophone {
    let writer: TrackWriter
    let session = AVCaptureSession()
    let device: AVCaptureDevice
    private let output = AVCaptureAudioDataOutput()
    private var runtimeFailure: NSObjectProtocol?

    private let requiredUID: String?

    // `fixedFormat` is the Bluetooth meeting path; the engine's format fallback keeps the native format.
    init(uid: String, writer: TrackWriter, fixedFormat: Bool = false) throws {
        guard let device = AVCaptureDevice(uniqueID: uid), device.isConnected,
              device.hasMediaType(.audio) else {
            throw failure("The selected microphone is unavailable to the audio capture session")
        }
        self.device = device
        self.writer = writer
        self.requiredUID = fixedFormat ? uid : nil
        super.init()
        let input = try AVCaptureDeviceInput(device: device)
        guard session.canAddInput(input), session.canAddOutput(output) else {
            throw failure("Unable to configure the selected microphone")
        }
        session.addInput(input)
        session.addOutput(output)
        if fixedFormat { output.audioSettings = bluetoothSessionSettings }
        output.setSampleBufferDelegate(self, queue: DispatchQueue(label: "jesinia.microphone.session"))
        runtimeFailure = NotificationCenter.default.addObserver(
            forName: AVCaptureSession.runtimeErrorNotification, object: session, queue: nil
        ) { [weak self] notification in
            let error = notification.userInfo?[AVCaptureSessionErrorKey] as? NSError
            var details: [String: Any] = ["trigger": "capture_session_runtime_error", "backend": "av_capture_session"]
            if let error {
                details["error_domain"] = error.domain
                details["error_code"] = error.code
            }
            self?.writer.markFailure(error?.localizedDescription ?? "Microphone capture session failed",
                                     code: "disconnected", details: details)
        }
    }

    func start() throws {
        session.startRunning()
        guard session.isRunning else {
            throw failure("The selected microphone could not start a capture session")
        }
    }

    func stop() {
        if let runtimeFailure {
            NotificationCenter.default.removeObserver(runtimeFailure)
            self.runtimeFailure = nil
        }
        output.setSampleBufferDelegate(nil, queue: nil)
        session.stopRunning()
    }

    deinit {
        if let runtimeFailure { NotificationCenter.default.removeObserver(runtimeFailure) }
    }

    func route() -> (uid: String?, details: [String: Any]) {
        let running = session.isRunning
        let connected = device.isConnected
        return (running && connected ? device.uniqueID : nil,
                ["session_running": running, "device_connected": connected])
    }

    func captureOutput(_ output: AVCaptureOutput, didOutput sample: CMSampleBuffer, from connection: AVCaptureConnection) {
        let delivered = connection.inputPorts.compactMap { ($0.input as? AVCaptureDeviceInput)?.device.uniqueID }.first
        let timestamp = session.synchronizationClock.map {
            CMSyncConvertTime(sample.presentationTimeStamp, from: $0, to: CMClockGetHostTimeClock()).seconds
        }.flatMap { $0.isFinite ? $0 : nil }
        deliverSessionSample(sample, deliveredUID: delivered, requiredUID: requiredUID,
                             hostSeconds: timestamp, writer: writer)
    }
}

enum LiveMicrophone {
    case engine(AVAudioEngine)
    case captureSession(any SessionMicrophone)

    var backend: String {
        switch self {
        case .engine: return "av_audio_engine"
        case .captureSession: return "av_capture_session"
        }
    }

    func currentRoute() -> (uid: String?, details: [String: Any]) {
        switch self {
        case .engine(let engine):
            var details: [String: Any] = ["engine_running": engine.isRunning]
            guard let unit = engine.inputNode.audioUnit else {
                details["route_read"] = "audio_unit_unavailable"
                return (nil, details)
            }
            var device = AudioDeviceID(0)
            var size = UInt32(MemoryLayout<AudioDeviceID>.size)
            let status = AudioUnitGetProperty(unit, kAudioOutputUnitProperty_CurrentDevice,
                kAudioUnitScope_Global, 0, &device, &size)
            details["current_device_status"] = status
            guard status == noErr else { return (nil, details) }
            let uid = readStringProperty(device, kAudioDevicePropertyDeviceUID)
            details["observed_device_id"] = device
            details["device_uid_status"] = uid.status
            return (uid.value, details)
        case .captureSession(let microphone):
            return microphone.route()
        }
    }

    func stop() {
        switch self {
        case .engine(let engine):
            engine.inputNode.removeTap(onBus: 0)
            engine.stop()
        case .captureSession(let microphone):
            microphone.stop()
        }
    }
}

// The engine's bound input must read back as the selected one by number and by UID. Core Audio
// can give a number to another device between enumeration and binding.
func boundInputUID(selected: String, device: AudioDeviceID, status: OSStatus,
                   boundDevice: AudioDeviceID, boundUID: String?) throws -> String {
    guard status == noErr, boundDevice == device, let boundUID, !boundUID.isEmpty, boundUID == selected else {
        throw failure("Effective microphone differs from selected input")
    }
    return boundUID
}
// Binds AVAudioEngine to one input, with a session retry if the engine rejects its format.
func openEngineMicrophone(_ uid: String, _ device: AudioDeviceID, _ mic: TrackWriter, _ details: inout [String: Any],
                          _ stage: inout String, _ send: ([String: Any]) -> Void) throws -> (live: LiveMicrophone, uid: String) {
    var deviceID = device
    stage = "bind_audio_unit"
    let e=AVAudioEngine();let node=e.inputNode;guard let unit=node.audioUnit else {throw failure("Microphone AudioUnit unavailable")}
    let status=AudioUnitSetProperty(unit,kAudioOutputUnitProperty_CurrentDevice,kAudioUnitScope_Global,0,&deviceID,UInt32(MemoryLayout<AudioDeviceID>.size))
    details["set_device_status"] = status
    guard status==noErr else{throw failure("Cannot select microphone: OSStatus \(status)")}
    stage = "verify_audio_unit_device"
    var actual=AudioDeviceID(0);var size=UInt32(MemoryLayout<AudioDeviceID>.size)
    let readStatus = AudioUnitGetProperty(unit,kAudioOutputUnitProperty_CurrentDevice,kAudioUnitScope_Global,0,&actual,&size)
    details["current_device_status"] = readStatus
    if readStatus == noErr { details["observed_device_id"] = actual }
    let observed = readStatus == noErr ? readStringProperty(actual, kAudioDevicePropertyDeviceUID).value : nil
    details["observed_microphone_uid"] = observed as Any? ?? NSNull()
    let effectiveUID = try boundInputUID(selected: uid, device: deviceID, status: readStatus,
                                         boundDevice: actual, boundUID: observed)
    var selected = details
    selected["event"] = "microphone_device_bound"
    selected["observed_microphone_uid"] = effectiveUID
    send(selected)
    node.installTap(onBus:0,bufferSize:4096,format:nil){buffer,time in if mic.isAccepting(), let copy=copyBuffer(buffer){mic.enqueue(copy,hostSeconds:time.isHostTimeValid ? AVAudioTime.seconds(forHostTime:time.hostTime):nil)} }
    e.prepare()
    stage = "start_audio_engine"
    do {
        try e.start()
        return (.engine(e), effectiveUID)
    } catch let error as NSError {
        e.stop()
        node.removeTap(onBus: 0)
        guard error.code == Int(kAudioUnitErr_FormatNotSupported),
              mic.snapshot().frames == 0 else { throw error }
        details["engine_error_domain"] = error.domain
        details["engine_error_code"] = error.code
        stage = "start_audio_capture_session"
        guard mic.isAccepting() else { throw failure("Microphone startup was abandoned") }
        let retry = try CaptureSessionMicrophone(uid: uid, writer: mic)
        try retry.start()
        details["event"] = "microphone_format_recovered"
        send(details)
        return (.captureSession(retry), uid)
    }
}

// The device-touching steps of microphone startup, replaceable by the self-test.
struct MicrophoneStartup {
    var devices: () throws -> [[String: Any]] = inputDevices
    var traits: (AudioDeviceID) -> InputTraits = inputTraits
    var permission: () async -> Bool = { await AVCaptureDevice.requestAccess(for: .audio) }
    var directSession: (String, TrackWriter) throws -> any SessionMicrophone = {
        try CaptureSessionMicrophone(uid: $0, writer: $1, fixedFormat: true)
    }
    var engine: (String, AudioDeviceID, TrackWriter, inout [String: Any], inout String,
                 ([String: Any]) -> Void) throws -> (live: LiveMicrophone, uid: String) = openEngineMicrophone
    var send: ([String: Any]) -> Void = emit
}
// Fails the track once the live route no longer reads back as the selected input.
func checkMicrophoneRoute(_ active: LiveMicrophone?, requested: String?, writer: TrackWriter) {
    guard let active, let requested, writer.snapshot().terminal == nil else { return }
    let route = active.currentRoute()
    guard route.uid != requested else { return }
    var details = route.details
    details["trigger"] = "device_readback"
    details["backend"] = active.backend
    details["requested_microphone_uid"] = requested
    details["observed_microphone_uid"] = route.uid as Any? ?? NSNull()
    writer.markFailure("Selected microphone disconnected or effective device changed; no fallback accepted",
                       code: "disconnected", details: details)
}
func startMicrophone(_ uid:String?,_ mic:TrackWriter, meeting: Bool,
                     using startup: MicrophoneStartup = MicrophoneStartup()) async -> (LiveMicrophone?,String?,String?) {
    if let uid=uid {
        var stage = "enumerate_inputs"
        var details: [String: Any] = [
            "source": "microphone", "requested_microphone_uid": uid, "bridge_pid": getpid()
        ]
        // Once the track is sealed the capture loop has given up on this startup.
        func send(_ event: [String: Any]) { if mic.isAccepting() { startup.send(event) } }
        func checkWanted() throws { guard mic.isAccepting() else { throw failure("Microphone startup was abandoned") } }
        do {
            let devices=try startup.devices();guard let device=devices.first(where: { ($0["uid"] as? String)==uid }), let deviceID=device["device_id"] as? AudioDeviceID else { throw failure("Selected microphone is unavailable; no silent default fallback") }
            details["requested_device_id"] = deviceID
            stage = "microphone_permission"
            let permission=await startup.permission();guard permission else { throw failure("Microphone permission denied") }
            try checkWanted()
            let traits = startup.traits(deviceID)
            if usesDirectSession(meeting: meeting, traits: traits) {
                stage = "start_bluetooth_capture_session"
                details["backend"] = "av_capture_session"
                let direct = try startup.directSession(uid, mic)
                do {
                    try direct.start()
                    let route = direct.route()
                    details.merge(route.details) { _, new in new }
                    guard route.uid == uid else { throw failure("Effective microphone differs from selected input") }
                } catch {
                    direct.stop()
                    throw error
                }
                var selected = details
                selected["event"] = "microphone_device_bound"
                selected["observed_microphone_uid"] = uid
                send(selected)
                return (.captureSession(direct), uid, nil)
            }
            stage = "open_audio_engine"
            let opened = try startup.engine(uid, deviceID, mic, &details, &stage, send)
            return (opened.live, opened.uid, nil)
        } catch let error as NSError {
            details["event"] = "source_failed"
            details["stage"] = stage
            details["error_domain"] = error.domain
            details["error_code"] = error.code
            details["message"] = error.localizedDescription
            send(details)
            return (nil, nil, "microphone: " + error.localizedDescription)
        }
    }
    return (nil,nil,nil)
}
struct LiveSystem { let stop: () async throws -> Void }
typealias SystemStart = (live: LiveSystem?, error: String?, code: String?)
func startSystemAudio(_ system: TrackWriter, send: @escaping ([String: Any]) -> Void) async -> SystemStart {
    do {
        let content=try await SCShareableContent.excludingDesktopWindows(false,onScreenWindowsOnly:true);guard let display=content.displays.first else{throw failure("No display available for system audio capture")}
        guard system.isAccepting() else { throw failure("System audio startup was abandoned") }
        let filter=SCContentFilter(display:display,excludingWindows:[]);let config=SCStreamConfiguration();config.width=2;config.height=2;config.minimumFrameInterval=CMTime(value:1,timescale:1);config.showsCursor=false;config.capturesAudio=true;config.excludesCurrentProcessAudio=true;config.sampleRate=48000;config.channelCount=2
        let output=SystemOutput(system);let capture=SCStream(filter:filter,configuration:config,delegate:output);try capture.addStreamOutput(output,type:.audio,sampleHandlerQueue:DispatchQueue(label:"jesinia.system"));try await capture.startCapture()
        // SCStream's delegate must survive through stopCapture.
        return (LiveSystem(stop: { defer { withExtendedLifetime(output) {} }; try await capture.stopCapture() }), nil, nil)
    } catch {
        let code = (error as NSError).code == SCStreamError.Code.userDeclined.rawValue
            ? "permission_denied" : "startup_failed"
        if system.isAccepting() { send(["event":"source_failed","source":"system","code":code,"message":error.localizedDescription]) }
        return (nil, "system: "+error.localizedDescription, code)
    }
}

// Runs one source's startup away from the capture loop, so a call that blocks cannot
// hold up Stop, heartbeats or the other source.
final class PendingStart<Value>: @unchecked Sendable {
    private let lock = NSLock(); private var value: Value?; private var abandoned = false
    private let discard: (Value) async -> Void
    init(discard: @escaping (Value) async -> Void, _ start: @escaping () async -> Value) {
        self.discard = discard
        Task.detached { [self] in
            let result = await start()
            if let late = deliver(result) { await discard(late) }
        }
    }
    private func deliver(_ result: Value) -> Value? {
        lock.lock(); defer { lock.unlock() }
        if abandoned { return result }
        value = result; return nil
    }
    // The result, once.
    func take() -> Value? { lock.lock(); defer { lock.unlock() }; let result = value; value = nil; return result }
    // A result that arrives from now on, or was never taken, is discarded away from the caller.
    func abandon() {
        lock.lock(); abandoned = true; let unused = value; value = nil; lock.unlock()
        if let unused { Task.detached { [discard] in await discard(unused) } }
    }
}

// Stops sources concurrently and stops waiting after `limit`. Returns each failure by source.
func stopSources(_ stops: [(source: String, stop: () async throws -> Void)], limit: Double) async -> [(source: String, message: String)] {
    final class Results: @unchecked Sendable {
        private let lock = NSLock(); private var finished: [String: String?] = [:]
        func finish(_ source: String, _ message: String?) { lock.lock(); finished[source] = .some(message); lock.unlock() }
        func read() -> [String: String?] { lock.lock(); defer { lock.unlock() }; return finished }
    }
    let results = Results()
    for (source, stop) in stops {
        Task.detached {
            do { try await stop(); results.finish(source, nil) }
            catch { results.finish(source, error.localizedDescription) }
        }
    }
    let deadline = monotonic() + limit
    while results.read().count < stops.count && monotonic() < deadline { try? await Task.sleep(nanoseconds: 10_000_000) }
    let finished = results.read()
    return stops.compactMap { source, _ in
        guard let result = finished[source] else { return (source, "Source did not finish stopping in time") }
        return result.map { (source, $0) }
    }
}

// What one microphone startup has reached. The device start limit counts from the permission answer.
final class StartupProgress: @unchecked Sendable {
    private let lock = NSLock(); private var asked = false; private var answered: Double?
    private var listed = false; private var stage: String?; private var message: String?
    func ask() { lock.lock(); asked = true; lock.unlock() }
    func answer() { lock.lock(); answered = monotonic(); lock.unlock() }
    func list() { lock.lock(); listed = true; lock.unlock() }
    func fail(stage: String?, message: String?) { lock.lock(); self.stage = stage; self.message = message; lock.unlock() }
    func state() -> (waiting: Bool, answered: Double?, listed: Bool, stage: String?, message: String?) {
        lock.lock(); defer { lock.unlock() }; return (asked && answered == nil, answered, listed, stage, message)
    }
}

// Keeps the preferred microphone's failure reports back until the backup decision, so a
// failure that a backup replaces cannot mark the microphone source as stopped.
final class HeldEvents: @unchecked Sendable {
    private let lock = NSLock(); private var held: [[String: Any]] = []; private var state: Bool?
    private let forward: ([String: Any]) -> Void
    init(forward: @escaping ([String: Any]) -> Void) { self.forward = forward }
    func receive(_ event: [String: Any]) {
        lock.lock(); defer { lock.unlock() }
        if state == nil { held.append(event) } else if state == true { forward(event) }
    }
    func release() {
        lock.lock(); defer { lock.unlock() }
        guard state == nil else { return }
        state = true; held.forEach(forward); held = []
    }
    // Returns what was held; anything later is dropped.
    func discard() -> [[String: Any]] {
        lock.lock(); defer { lock.unlock() }
        state = false; let events = held; held = []; return events
    }
}

// The device and process inputs of one capture, replaceable by the self-test.
struct CaptureEnvironment {
    var microphone = MicrophoneStartup()
    var startSystem: (TrackWriter, @escaping ([String: Any]) -> Void) async -> SystemStart = { await startSystemAudio($0, send: $1) }
    var microphoneDenied: () -> Bool = {
        let status = AVCaptureDevice.authorizationStatus(for: .audio)
        return status == .denied || status == .restricted
    }
    var send: ([String: Any]) -> Void = emit
    var listenForStop: (StopFlag) -> Void = { stop in
        DispatchQueue.global().async {
            while let line = readLine() {
                let words = line.split(separator: " ")
                if words.first == "stop" { stop.stop(at: words.count > 1 ? Double(words[1]) : nil); return }
            }
            stop.stop(reason: "controller_disconnected")
        }
    }
    // Seconds. `startupLimit` covers a source from startup to its first saved audio.
    var startupLimit = 12.0
    var permissionLimit = 60.0
    // How long `capture_started` waits for sources; it must stay well inside the controller's 20 s.
    var announceLimit = 2.0
    var heartbeat = 1.0
    var teardownLimit = 3.0
}

struct CaptureRunPolicy {
    let maximum: Double?
    let origin: Double
    let started: Double
    private(set) var lastWake: Double?
    private var sleepOffset: Double

    init(maximum: Double?, origin: Double, started: ClockSample) {
        self.maximum = maximum; self.origin = origin; self.started = started.awake
        self.sleepOffset = started.sleepOffset
    }

    static func maximum(from request: [String: Any], dictation: Bool) throws -> Double? {
        if let duration = request["duration"] as? [String: Any] {
            switch duration["mode"] as? String {
            case "user_stopped" where !dictation: return nil
            case "dictation" where dictation: return 120
            case "timed" where !dictation:
                if let limit = duration["maximum_seconds"] as? Int, (1...7200).contains(limit) { return Double(limit) }
            default: break
            }
            throw failure("Invalid capture duration")
        }
        // Legacy requests keep their finite limit.
        if dictation { return min(120, max(1, (request["maximum_seconds"] as? NSNumber)?.doubleValue ?? 120)) }
        return min(7200, max(1, (request["maximum_seconds"] as? NSNumber)?.doubleValue ?? 7200))
    }

    mutating func observe(_ clock: ClockSample) -> Bool {
        let woke = clock.sleepOffset - sleepOffset >= 0.1
        sleepOffset = clock.sleepOffset
        if woke { lastWake = clock.awake }
        return woke
    }

    func timeLimitReached(at now: Double) -> Bool { maximum.map { now >= origin + $0 } ?? false }

    func sourceStalled(at now: Double, frames: Int64, lastWrite: Double) -> Bool {
        let reference = max(lastWake ?? started, frames > 0 ? lastWrite : started)
        return now >= reference + (frames > 0 ? 3 : 12)
    }

    func retireStalled(_ writer: TrackWriter, at now: Double) {
        let source = writer.snapshot()
        if source.terminal == nil && sourceStalled(at: now, frames: source.frames, lastWrite: source.lastWrite) {
            writer.markFailure("Source stopped delivering usable buffers", code: "stalled")
        }
    }

    // A source that has saved nothing yet. Sleep restarts the allowance.
    func startupExpired(at now: Double, since reference: Double, limit: Double) -> Bool {
        now >= max(reference, lastWake ?? reference) + limit
    }

    func sourceStopReason(_ writers: [TrackWriter]) -> String? {
        let terminals = writers.compactMap { $0.snapshot().terminal }
        guard terminals.count == writers.count else { return nil }
        return !terminals.isEmpty && terminals.allSatisfy { $0 == "format_limit" } ? "format_limit" : "sources_unavailable"
    }
}

func record(_ o: [String: Any], using environment: CaptureEnvironment = CaptureEnvironment()) async throws -> [String: Any] {
    guard let folder = o["directory"] as? String, let sessionID = o["id"] as? String else { throw failure("Missing recording directory or ID") }
    let directory = URL(fileURLWithPath: folder)
    try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
    let dictation = o["dictation"] as? Bool ?? false
    let maximum = try CaptureRunPolicy.maximum(from: o, dictation: dictation)
    let durationMode = maximum == nil ? "user_stopped" : (dictation ? "dictation" : "timed")
    let origin = monotonic()
    let space = CaptureSpace { CaptureSpace.available(at: directory) }
    let send = environment.send
    let issues = CaptureHealth(send: send)
    let initialSpaceStop = space.check(issues)
    let requestedUID = o["microphone_uid"] as? String
    // A meeting's explicitly configured second input, tried at most once.
    var backupUID = (o["backup_microphone_uid"] as? String).flatMap { uid in
        requestedUID != nil && uid != requestedUID ? uid : nil
    }
    let configuredBackupUID = backupUID
    let held: HeldEvents? = backupUID == nil ? nil : HeldEvents { event in
        if event["event"] as? String == "capture_health", let code = event["code"] as? String {
            issues.issue(code, source: event["source"] as? String, message: event["message"] as? String ?? code, details: event)
        } else { send(event) }
    }
    let microphoneIssues = held.map { held in CaptureHealth(send: held.receive) } ?? issues
    func microphoneWriter(_ health: CaptureHealth) -> TrackWriter {
        TrackWriter(source: "microphone", directory: directory, origin: origin, dictation: dictation, space: space, issues: health)
    }
    var mic = microphoneWriter(microphoneIssues)
    let system = TrackWriter(source: "system", directory: directory, origin: origin, space: space, issues: issues)
    let stop = StopFlag()
    environment.listenForStop(stop)
    let requestedSystem = o["system_audio"] as? Bool ?? false

    typealias MicrophoneStart = (live: LiveMicrophone?, uid: String?, name: String?, error: String?)
    var progress = StartupProgress()
    var microphoneSince = origin
    var currentUID = requestedUID
    func beginMicrophone(_ uid: String, _ writer: TrackWriter, _ progress: StartupProgress,
                         report: @escaping ([String: Any]) -> Void) -> PendingStart<MicrophoneStart> {
        var startup = environment.microphone
        let devices = startup.devices
        startup.devices = { let found = try devices(); progress.list(); return found }
        let requestPermission = startup.permission
        startup.permission = {
            progress.ask(); let granted = await requestPermission(); progress.answer(); return granted
        }
        startup.send = { event in
            if event["event"] as? String == "source_failed" {
                progress.fail(stage: event["stage"] as? String, message: event["message"] as? String)
            }
            report(event)
        }
        let prepared = startup
        return PendingStart(discard: { $0.live?.stop() }) {
            let (live, effective, error) = await startMicrophone(uid, writer, meeting: !dictation, using: prepared)
            // Read here: a stuck audio system must not reach the capture loop.
            let name = effective.flatMap { found in
                (try? prepared.devices())?.first { $0["uid"] as? String == found }?["name"] as? String
            }
            return (live, effective, name, error)
        }
    }
    var microphonePending: PendingStart<MicrophoneStart>?
    var systemPending: PendingStart<SystemStart>?
    if initialSpaceStop == nil, let uid = requestedUID {
        microphonePending = beginMicrophone(uid, mic, progress, report: held?.receive ?? send)
    }
    if initialSpaceStop == nil && requestedSystem {
        let start = environment.startSystem
        systemPending = PendingStart(discard: { try? await $0.live?.stop() }) { await start(system, send) }
    }

    var engine: LiveMicrophone?; var stream: LiveSystem?
    var effectiveUID: String?; var effectiveName: String?
    var errors: [String] = []
    // A dictation primary failure that may still be recovered by its backup.
    var pendingPrimaryError: String?
    // Sources whose startup has not failed; capture ends when all of them are terminal.
    var microphoneExpected = microphonePending != nil; var systemExpected = systemPending != nil
    var announced = false
    var configurationObserver: NSObjectProtocol?
    defer { if let observer = configurationObserver { NotificationCenter.default.removeObserver(observer) } }

    func microphoneFields() -> [String: Any] {
        ["requested_microphone_uid": requestedUID as Any? ?? NSNull(),
         "effective_microphone_uid": effectiveUID as Any? ?? NSNull(),
         "effective_microphone_name": effectiveName as Any? ?? NSNull(),
         "microphone_backend": engine?.backend as Any? ?? NSNull()]
    }
    func settleStarts() {
        if let result = microphonePending?.take() {
            microphonePending = nil
            engine = result.live; effectiveUID = result.uid; effectiveName = result.name
            if let error = result.error {
                if dictation && backupUID != nil && currentUID == requestedUID {
                    pendingPrimaryError = error
                } else {
                    errors.append(error)
                }
                microphoneExpected = false
                mic.markFailure(error, code: environment.microphoneDenied() ? "permission_denied" : "startup_failed")
            }
            if case .engine(let active)? = engine {
                let writer = mic
                configurationObserver = NotificationCenter.default.addObserver(forName: .AVAudioEngineConfigurationChange, object: active, queue: nil) { _ in
                    writer.markFailure("Microphone engine reconfigured; retained audio from the selected input",
                                    code: "disconnected", details: ["trigger": "engine_configuration_change", "backend": "av_audio_engine"])
                }
            }
            if announced && engine != nil {
                var event = microphoneFields(); event["event"] = "microphone_started"
                event["elapsed_ms"] = Int((monotonic() - origin) * 1000)
                send(event)
            }
        }
        if let result = systemPending?.take() {
            systemPending = nil
            stream = result.live
            if let error = result.error {
                errors.append(error); systemExpected = false
                system.markFailure(error, code: result.code ?? "startup_failed")
            }
        }
        // A track that failed during startup no longer wants that startup's result.
        if let pending = microphonePending, mic.snapshot().terminal != nil {
            pending.abandon(); microphonePending = nil; microphoneExpected = false
        }
        if let pending = systemPending, system.snapshot().terminal != nil {
            pending.abandon(); systemPending = nil; systemExpected = false
        }
    }
    func announce() {
        guard !announced else { return }
        announced = true
        var event = microphoneFields()
        event["event"] = "capture_started"; event["bridge_pid"] = getpid()
        event["unix_time_ms"] = Int(Date().timeIntervalSince1970 * 1000)
        event["elapsed_ms"] = Int((monotonic() - origin) * 1000)
        event["duration_mode"] = durationMode
        send(event)
    }

    var policy = CaptureRunPolicy(maximum: maximum, origin: origin, started: clockSample())
    var nextHealth = policy.started
    // Fails a source that has saved nothing within its allowance, started or not.
    func expireStartup(_ writer: TrackWriter, pending: Bool, at now: Double, since: Double, limit: Double) -> String? {
        let source = writer.snapshot()
        guard source.terminal == nil, source.frames == 0,
              policy.startupExpired(at: now, since: since, limit: limit) else { return nil }
        let message = pending ? "Source did not start in time" : "Source started but delivered no usable audio"
        writer.markFailure(message, code: pending ? "startup_failed" : "stalled",
                           details: ["trigger": pending ? "startup_timeout" : "no_first_buffer"])
        return writer.source + ": " + message
    }
    // Set once the preferred input has failed and is being shut out.
    var fence: (deadline: Double, stopped: PendingStart<Bool>?, stopDone: Bool, code: String)?
    var failover: [String: Any]?
    func keepPreferred(_ why: String? = nil) {
        backupUID = nil; fence = nil
        if let why { errors.append("microphone: backup not used: " + why) }
        held?.release()
    }
    // Replaces the preferred input only when it failed for its own reasons before saving
    // anything, and only once it is proven unable to write.
    func considerBackup(at now: Double) {
        guard let backup = backupUID else { return }
        let source = mic.snapshot()
        if source.frames > 0 { keepPreferred(); return }
        guard let code = source.terminal else { return }
        if fence == nil {
            let reached = progress.state()
            guard ["startup_failed", "stalled", "disconnected", "format_changed", "timestamp_jump"].contains(code),
                  reached.listed, !reached.waiting, reached.stage != "microphone_permission",
                  !environment.microphoneDenied() else { keepPreferred(); return }
            if let observer = configurationObserver { NotificationCenter.default.removeObserver(observer); configurationObserver = nil }
            microphonePending?.abandon(); microphonePending = nil
            var stopped: PendingStart<Bool>?
            if let live = engine {
                let limit = environment.teardownLimit
                stopped = PendingStart(discard: { _ in }) { await stopSources([("microphone", { live.stop() })], limit: limit).isEmpty }
                engine = nil
            }
            fence = (now + environment.teardownLimit + 0.5, stopped, stopped == nil, code)
        }
        guard var current = fence else { return }
        if !current.stopDone, let result = current.stopped?.take() {
            guard result else { keepPreferred("the preferred input did not stop"); return }
            current.stopDone = true; fence = current
        }
        guard current.stopDone, let unused = mic.neverOpened() else {
            if now >= current.deadline { keepPreferred("the preferred input could not be shut out") }
            return
        }
        guard unused else { keepPreferred(); return }
        // Stop, the time limit and storage can all have changed while waiting.
        if stop.requested() != nil || policy.timeLimitReached(at: now) || space.reason() != nil { keepPreferred(); return }
        let reached = progress.state()
        let reports = held?.discard() ?? []
        let primary = reports.first { $0["event"] as? String == "capture_health" }
        var details: [String: Any] = ["requested_microphone_uid": requestedUID as Any? ?? NSNull(),
                                      "backup_microphone_uid": backup, "primary_code": current.code,
                                      "elapsed_ms": Int((now - origin) * 1000)]
        details["primary_stage"] = reached.stage
        details["primary_trigger"] = primary?["trigger"]
        details["primary_message"] = reached.message ?? primary?["message"] as? String
        failover = details
        issues.issue("backup_microphone", source: "microphone",
                     message: "The preferred microphone did not start; trying the configured backup", details: details)
        // Dictation inserts the backup's text; real capture errors still retain it.
        if !dictation {
            errors.append("microphone: preferred input did not start; the configured backup was tried")
        }
        // The primary failure stays in failover/health details, not in errors
        // that would retain a recovered dictation. Unrecovered errors are
        // appended before the report below.
        pendingPrimaryError = nil
        backupUID = nil; fence = nil
        currentUID = backup; effectiveUID = nil; effectiveName = nil
        mic = microphoneWriter(issues); progress = StartupProgress(); microphoneSince = now
        microphoneExpected = true
        if announced { var event = microphoneFields(); event["event"] = "microphone_switching"; send(event) }
        microphonePending = beginMicrophone(backup, mic, progress, report: send)
    }
    var reason = initialSpaceStop
    while reason == nil {
        let clock = clockSample()
        if policy.observe(clock) {
            issues.issue("sleep_wake", message: "System slept during capture; sleep time is excluded from the audio clock")
        }
        settleStarts()
        if (microphonePending == nil && systemPending == nil) || clock.awake >= origin + environment.announceLimit { announce() }
        if space.reason() != nil { reason = space.check(issues); break }
        if let request = stop.requested() { reason = request.reason; break }
        if policy.timeLimitReached(at: clock.awake) { reason = "time_limit"; break }
        if clock.awake >= nextHealth {
            reason = space.check(issues)
            if reason != nil { break }
            checkMicrophoneRoute(engine, requested: currentUID, writer: mic)
            if microphoneExpected {
                let asked = progress.state()
                if let error = expireStartup(mic, pending: microphonePending != nil, at: clock.awake,
                                             since: asked.answered ?? microphoneSince,
                                             limit: asked.waiting ? environment.permissionLimit : environment.startupLimit) {
                    if dictation && backupUID != nil && currentUID == requestedUID {
                        pendingPrimaryError = error
                    } else {
                        errors.append(error)
                    }
                    if microphonePending != nil { microphoneExpected = false }
                }
            }
            if systemExpected, let error = expireStartup(system, pending: systemPending != nil, at: clock.awake,
                                                         since: origin, limit: environment.startupLimit) {
                errors.append(error)
                if systemPending != nil { systemExpected = false }
            }
            settleStarts()
            // Sources that have saved audio are retired once it stops arriving.
            for writer in [mic, system] where writer.snapshot().frames > 0 { policy.retireStalled(writer, at: clock.awake) }
            if announced {
                send(["event": "health", "elapsed_seconds": clock.awake-origin, "microphone": mic.health(at: clock.awake), "system": system.health(at: clock.awake)])
            }
            nextHealth = clock.awake + environment.heartbeat
        }
        considerBackup(at: clock.awake)
        // A failed preferred input keeps the capture open until the backup is decided.
        if backupUID == nil || mic.snapshot().terminal == nil {
            let sources = [microphoneExpected ? mic : nil, systemExpected ? system : nil].compactMap { $0 }
            if let sourceStop = policy.sourceStopReason(sources) { reason = sourceStop; break }
        }
        try await Task.sleep(nanoseconds: dictation ? 15_000_000 : 100_000_000)
    }

    settleStarts()
    // The controller expects the acknowledgement even when Stop arrives during startup.
    announce()
    send(["event": "capture_finalizing", "stop_reason": reason ?? "sources_unavailable"])
    if dictation {
        try await finishCapture(mic, cutoff: stop.requested()?.time ?? monotonic())
        settleStarts()
        checkMicrophoneRoute(engine, requested: currentUID, writer: mic)
    }
    // Seal before abandoning, so an abandoned startup sees that nothing is wanted.
    for (writer, pending) in [(mic, microphonePending != nil), (system, systemPending != nil)] where pending {
        let source = writer.snapshot()
        if source.terminal == nil && source.frames == 0 {
            let message = "Recording stopped before the source started"
            errors.append(writer.source + ": " + message)
            writer.markFailure(message, code: "startup_failed", details: ["trigger": "stopped_during_startup"])
        }
    }
    mic.seal(); system.seal()
    microphonePending?.abandon(); systemPending?.abandon()
    var stops: [(source: String, stop: () async throws -> Void)] = []
    if let live = engine { stops.append(("microphone", { live.stop() })) }
    if let live = stream { stops.append(("system", live.stop)) }
    for failed in await stopSources(stops, limit: environment.teardownLimit) {
        errors.append(failed.message)
        issues.issue("source_stop_failed", source: failed.source, message: failed.message)
    }
    if let pending = pendingPrimaryError { errors.append(pending) }
    let micReport = try mic.report()
    let sysReport = try system.report()
    held?.release()
    if space.reason() != nil { reason = space.check(issues) }
    let duration = Int((monotonic()-origin)*1000)
    let report: [String: Any] = [
        "id": sessionID, "sourceAlignment": ["microphone": micReport, "system": sysReport],
        "elapsedDurationMs": duration, "requestedSystemAudio": requestedSystem,
        "requestedMicrophoneUID": requestedUID as Any? ?? NSNull(),
        "backupMicrophoneUID": configuredBackupUID as Any? ?? NSNull(),
        "microphoneFailover": failover as Any? ?? NSNull(),
        "effectiveMicrophoneUID": effectiveUID as Any? ?? NSNull(),
        "effectiveMicrophoneName": effectiveName as Any? ?? NSNull(), "errors": errors, "duration_mode": durationMode,
        "stop_reason": reason ?? "sources_unavailable", "health_events": issues.report()
    ]
    let data = try JSONSerialization.data(withJSONObject: report, options: [.prettyPrinted,.sortedKeys])
    try data.write(to: directory.appendingPathComponent("meeting-recording-metadata.json"), options: .atomic)
    let title = o["title"] as? String ?? "Meeting"
    let manifest: [String: Any] = ["schema": "com.parakeet.local.capture", "schemaVersion": 1,
        "meeting": ["id": sessionID, "title": title, "createdAt": o["created_at"] as? String ?? ISO8601DateFormatter().string(from: Date()), "durationMs": duration]]
    try JSONSerialization.data(withJSONObject: manifest, options: [.prettyPrinted,.sortedKeys]).write(to: directory.appendingPathComponent("manifest.json"), options: .atomic)
    return report
}

struct Binding: Decodable {let id:String;let key:String;let modifiers:[String];let enabled:Bool}
final class Hotkeys {
    var port: CFMachPort?;var bindings:[Binding]=[];var down:[Int64:(binding:String,press:ClockSample)]=[:]
    let keycodes:[String:Int64]=["home":115,"end":119,"pageup":116,"pagedown":121,"f1":122,"f2":120,"f3":99,"f4":118,"f5":96,"f6":97,"f7":98,"f8":100,"f9":101,"f10":109,"f11":103,"f12":111,"space":49,
        "f13":105,"f14":107,"f15":113,"f16":106,"f17":64,"f18":79,"f19":80,"f20":90,
        "left":123,"right":124,"up":126,"down":125,"tab":48,"enter":36,"backspace":51,"delete":117,
        "right_cmd":54,"right_alt":61,"right_shift":60,"fn":63,"right_ctrl":62,"1":18,"2":19,"3":20,"4":21,"5":23,"6":22,"7":26,"8":28,"9":25,"0":29]
    // Returns whether the event is consumed.
    func dispatch(_ type:CGEventType,_ event:CGEvent,target:() throws->[String:Any],send:([String:Any])->Void)->Bool {
        if type == .tapDisabledByTimeout || type == .tapDisabledByUserInput {down.removeAll();send(["event":"cancel","reason":"event_tap_disabled"]);if let port=port{CGEvent.tapEnable(tap:port,enable:true)};return false}
        let code=event.getIntegerValueField(.keyboardEventKeycode)
        // Modifier keys have no ordinary keyDown/keyUp pair. Inspect the
        // changed physical key, never the Fn flag on an arrow or F-key event.
        let pressed: Bool
        switch (type, code) {
        case (.flagsChanged, 63):
            pressed = event.flags.contains(.maskSecondaryFn)
        case (.flagsChanged, 54), (.flagsChanged, 60...62):
            // Device-specific NX masks identify a release while the opposite side stays down.
            let masks: (UInt64, UInt64, CGEventFlags)
            switch code {
            case 54: masks = (0x18, 0x10, .maskCommand)
            case 60: masks = (0x06, 0x04, .maskShift)
            case 61: masks = (0x60, 0x40, .maskAlternate)
            default: masks = (0x2001, 0x2000, .maskControl)
            }
            let sides = event.flags.rawValue & masks.0
            pressed = sides == 0 ? event.flags.contains(masks.2) : sides & masks.1 != 0
        case (.flagsChanged, _): return false
        case (.keyDown, _): pressed = true
        case (.keyUp, _): pressed = false
        default: return false
        }
        if !pressed {
            guard let owner = down.removeValue(forKey: code) else { return false }
            send(keyUpEvent(binding: owner.binding, timestamp: NSEvent(cgEvent: event)?.timestamp,
                            press: owner.press, handling: clockSample()))
            return true
        }
        if code == 53 {
            guard !down.isEmpty else { return false }
            down.removeAll()
            send(["event":"cancel","reason":"escape"])
            return true
        }
        if down[code] != nil{return true}
        // Holding the key after Escape must not restart a cancelled dictation.
        if type == .keyDown && event.getIntegerValueField(.keyboardEventAutorepeat) != 0 { return false }
        // Sampled before the slow focus lookup, to precede even a short hold's release.
        let press=clockSample()
        var modifiers:[String]=[];for (flag,name) in [(CGEventFlags.maskCommand,"cmd"),(.maskControl,"ctrl"),(.maskAlternate,"alt"),(.maskShift,"shift")]{if event.flags.contains(flag){modifiers.append(name)}}
        if let own = [54:"cmd", 60:"shift", 61:"alt", 62:"ctrl"][code] {
            modifiers.removeAll { $0 == own }
        }
        // Resolve only modified letter candidates using the current keyboard layout.
        // Releases still use the physical key that owned the press.
        var letter: String?
        if type == .keyDown && modifiers.contains(where: { $0 != "shift" })
            && bindings.contains(where: { isLetter($0.key) && $0.modifiers.sorted() == modifiers.sorted() }) {
            letter = NSEvent(cgEvent: event)?.characters(byApplyingModifiers: [])?.lowercased()
        }
        if let binding=bindings.first(where:{(keycodes[$0.key.lowercased()]==code || letter == $0.key.lowercased()) && $0.modifiers.sorted()==modifiers.sorted()}){down[code]=(binding.id,press);do{send(["event":"down","binding":binding.id,"target":try target()])}catch{send(["event":"unavailable","reason":error.localizedDescription])};return true}
        return false
    }
    private func isLetter(_ key: String) -> Bool {
        key.count == 1 && key.first?.isASCII == true && key.first?.isLetter == true
    }
    func run(path:String, silentMicrophone: String? = nil) throws {
        if let uid = silentMicrophone {
            guard AVCaptureDevice.authorizationStatus(for: .audio) == .authorized,
                  AXIsProcessTrusted(), CGPreflightListenEventAccess() else {
                throw failure("Dictation permissions changed before the listener became ready")
            }
            guard try inputDevices().contains(where: { ($0["uid"] as? String) == uid }) else {
                throw failure("The selected microphone is unavailable")
            }
        }
        bindings=try JSONDecoder().decode([Binding].self,from:Data(contentsOf:URL(fileURLWithPath:path))).filter(\.enabled)
        for b in bindings{guard keycodes[b.key.lowercased()] != nil || isLetter(b.key) else{throw failure("Unsupported native shortcut key: "+b.key)}}
        let mask=CGEventMask(1<<CGEventType.keyDown.rawValue | 1<<CGEventType.keyUp.rawValue | 1<<CGEventType.flagsChanged.rawValue)
        let pointer=Unmanaged.passUnretained(self).toOpaque()
        port=CGEvent.tapCreate(tap:.cgSessionEventTap,place:.headInsertEventTap,options:.defaultTap,eventsOfInterest:mask,callback:{_,type,event,pointer in
            guard let pointer=pointer else{return Unmanaged.passUnretained(event)};let this=Unmanaged<Hotkeys>.fromOpaque(pointer).takeUnretainedValue()
            return this.dispatch(type,event,target:{try target()},send:emit) ? nil:Unmanaged.passUnretained(event)
        },userInfo:pointer)
        guard let port = port else {
            var missing: [String] = []
            if !AXIsProcessTrusted() { missing.append("Accessibility") }
            if !CGPreflightListenEventAccess() { missing.append("Input Monitoring") }
            if !missing.isEmpty {
                let name = Bundle.main.object(forInfoDictionaryKey: "CFBundleName") as? String ?? "Jesinia"
                throw failure("Enable " + name + " under Privacy & Security → " + missing.joined(separator: " and ") + ". Reopen the app and retry.")
            }
            throw failure("macOS could not start the shortcut listener. Check for another app using the same shortcuts and retry.")
        }
        let source=CFMachPortCreateRunLoopSource(kCFAllocatorDefault,port,0);CFRunLoopAddSource(CFRunLoopGetCurrent(),source,.commonModes);CGEvent.tapEnable(tap:port,enable:true);emit(["event":"hotkeys_ready","active":bindings.count]);CFRunLoopRun()
    }
}
// Feeds synthetic buffers to the dictation finishing code. Opens no device and asks for no permission.
// Stands in for a live session so startup, disconnect and route loss run without a device.
final class FakeSessionMicrophone: SessionMicrophone {
    var liveUID: String?; var startError: Error?; private(set) var starts = 0; private(set) var stops = 0
    init(uid: String) { liveUID = uid }
    var onStart: (() throws -> Void)?; var onStop: (() -> Void)?
    func start() throws { starts += 1; if let startError { throw startError }; try onStart?() }
    func stop() { stops += 1; onStop?() }
    func route() -> (uid: String?, details: [String: Any]) { (liveUID, ["session_running": liveUID != nil]) }
}
func syntheticSample(_ format: AudioStreamBasicDescription, frames: Int) throws -> CMSampleBuffer {
    var asbd = format
    var description: CMAudioFormatDescription?
    guard CMAudioFormatDescriptionCreate(allocator: nil, asbd: &asbd, layoutSize: 0, layout: nil, magicCookieSize: 0, magicCookie: nil, extensions: nil, formatDescriptionOut: &description) == noErr, let description else { throw failure("No synthetic format") }
    var sample: CMSampleBuffer?
    guard CMAudioSampleBufferCreateWithPacketDescriptions(allocator: nil, dataBuffer: nil, dataReady: false, makeDataReadyCallback: nil, refcon: nil, formatDescription: description, sampleCount: frames, presentationTimeStamp: .zero, packetDescriptions: nil, sampleBufferOut: &sample) == noErr, let sample else { throw failure("No synthetic sample") }
    let nonInterleaved = asbd.mFormatFlags & kAudioFormatFlagIsNonInterleaved != 0
    let channels = Int(asbd.mChannelsPerFrame)
    let list = AudioBufferList.allocate(maximumBuffers: nonInterleaved ? channels : 1)
    defer { list.unsafeMutablePointer.deallocate() }
    let bytes = frames * Int(asbd.mBytesPerFrame)
    for index in 0..<list.count {
        list[index] = AudioBuffer(mNumberChannels: UInt32(nonInterleaved ? 1 : channels), mDataByteSize: UInt32(bytes), mData: calloc(1, bytes))
    }
    defer { for buffer in list { free(buffer.mData) } }
    guard CMSampleBufferSetDataBufferFromAudioBufferList(sample, blockBufferAllocator: nil, blockBufferMemoryAllocator: nil, flags: 0, bufferList: list.unsafePointer) == noErr,
          CMSampleBufferSetDataReady(sample) == noErr else { throw failure("No synthetic audio data") }
    return sample
}
func bluetoothInputSelfTest(_ directory: URL) async throws -> [String] {
    try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
    var passed: [String] = []
    func require(_ condition: Bool, _ name: String) throws { guard condition else { throw failure("bluetooth input: " + name) } }
    let bluetooth = kAudioDeviceTransportTypeBluetooth
    let mono = InputTraits(transport: bluetooth, channels: 1)
    try require(usesDirectSession(meeting: true, traits: mono), "classic mono")
    try require(usesDirectSession(meeting: true, traits: InputTraits(transport: kAudioDeviceTransportTypeBluetoothLE, channels: 1)), "low energy mono")
    try require(!usesDirectSession(meeting: false, traits: mono), "dictation must keep the engine")
    for traits in [InputTraits(transport: kAudioDeviceTransportTypeUSB, channels: 1),
                   InputTraits(transport: kAudioDeviceTransportTypeBuiltIn, channels: 1),
                   InputTraits(transport: kAudioDeviceTransportTypeAggregate, channels: 1),
                   InputTraits(transport: nil, channels: 1), InputTraits(transport: bluetooth, channels: nil),
                   InputTraits(transport: bluetooth, channels: 0), InputTraits(transport: bluetooth, channels: 2)] {
        try require(!usesDirectSession(meeting: true, traits: traits), "unexpected direct session")
    }
    passed.append("bluetooth_routing")

    // AVFoundation raises on unsupported keys. An unattached output opens no device, and
    // does not report the settings back, so delivery is checked per buffer instead.
    AVCaptureAudioDataOutput().audioSettings = bluetoothSessionSettings

    let origin = monotonic()
    var events: [[String: Any]] = []
    var failures: [[String: Any]] = []
    // Health reports each source and code once, so every track gets its own.
    func writer(_ source: String, _ name: String) throws -> TrackWriter {
        let folder = directory.appendingPathComponent(name)
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        return TrackWriter(source: source, directory: folder, origin: origin, issues: CaptureHealth(send: { failures.append($0) }))
    }
    let fixed = AudioStreamBasicDescription(mSampleRate: 48_000, mFormatID: kAudioFormatLinearPCM,
        mFormatFlags: kAudioFormatFlagIsFloat | kAudioFormatFlagIsPacked, mBytesPerPacket: 4, mFramesPerPacket: 1,
        mBytesPerFrame: 4, mChannelsPerFrame: 1, mBitsPerChannel: 32, mReserved: 0)
    func changed(_ change: (inout AudioStreamBasicDescription) -> Void) -> AudioStreamBasicDescription { var format = fixed; change(&format); return format }
    let wrong: [(String, AudioStreamBasicDescription)] = [
        ("rate", changed { $0.mSampleRate = 24_000 }),
        ("layout", changed { $0.mFormatFlags |= kAudioFormatFlagIsNonInterleaved }),
        ("channels", changed { $0.mChannelsPerFrame = 2; $0.mBytesPerFrame = 8; $0.mBytesPerPacket = 8 }),
        ("integer", changed { $0.mFormatFlags = kAudioFormatFlagIsSignedInteger | kAudioFormatFlagIsPacked; $0.mBitsPerChannel = 16; $0.mBytesPerFrame = 2; $0.mBytesPerPacket = 2 }),
    ]
    func deliver(_ track: TrackWriter, _ format: AudioStreamBasicDescription, uid: String? = "input", required: String? = "input", offset: Double = 0) throws {
        deliverSessionSample(try syntheticSample(format, frames: 4800), deliveredUID: uid, requiredUID: required, hostSeconds: monotonic() + offset, writer: track)
    }

    let silent = try writer("microphone", "silent")
    try require(silent.health(at: monotonic())["first_buffer_ready"] as? Bool == false, "ready before any write")
    try deliver(silent, fixed); try deliver(silent, fixed, offset: 0.1)
    let silentReport = try silent.report()
    try require(silent.health(at: monotonic())["first_buffer_ready"] as? Bool == true
        && silentReport["writtenFrameCount"] as? Int64 == 9600 && silentReport["sampleRate"] as? Double == 48_000
        && silentReport["peakAmplitude"] as? Float == 0 && silentReport["readable"] as? Bool == true, "silence not saved \(silentReport)")
    passed.append("bluetooth_silent_write_ready")

    for (name, format) in wrong {
        let track = try writer("microphone", "wrong-" + name)
        try deliver(track, format); try deliver(track, fixed)
        let report = try track.report()
        try require(report["writtenFrameCount"] as? Int64 == 0 && report["terminal_code"] as? String == "format_changed"
            && track.health(at: monotonic())["first_buffer_ready"] as? Bool == false, "accepted wrong \(name)")
    }
    let transition = try writer("microphone", "transition")
    try deliver(transition, fixed); try deliver(transition, wrong[1].1, offset: 0.1); try deliver(transition, fixed, offset: 0.2)
    let transitionReport = try transition.report()
    try require(transitionReport["writtenFrameCount"] as? Int64 == 4800 && transitionReport["terminal_code"] as? String == "format_changed", "transition lost or extended audio")
    let fallback = try writer("microphone", "native-fallback")
    try deliver(fallback, wrong[0].1, uid: nil, required: nil)
    try require(try fallback.report()["writtenFrameCount"] as? Int64 == 4800, "engine fallback format changed")
    passed.append("bluetooth_format_gate")

    let foreign = try writer("microphone", "foreign")
    try deliver(foreign, fixed, uid: "other"); try deliver(foreign, fixed)
    try require(try foreign.report()["writtenFrameCount"] as? Int64 == 0 && foreign.snapshot().terminal == "disconnected", "foreign device accepted")
    passed.append("bluetooth_delivered_uid")

    var sessions: [FakeSessionMicrophone] = []
    var startError: Error?
    var routeUID: String? = "input"
    var startup = MicrophoneStartup()
    // Two devices share a name; only the exact UID's input traits decide.
    startup.devices = { [["device_id": AudioDeviceID(1), "uid": "input-other", "name": "Shared name", "is_default": true],
                         ["device_id": AudioDeviceID(2), "uid": "input", "name": "Shared name", "is_default": false]] }
    var inspected: [AudioDeviceID] = []
    startup.traits = { inspected.append($0); return mono }
    startup.permission = { true }
    startup.directSession = { uid, _ in
        let session = FakeSessionMicrophone(uid: uid); session.startError = startError; session.liveUID = routeUID; sessions.append(session); return session
    }
    startup.send = { events.append($0) }

    let system = try writer("system", "preserved")
    let pcm = AVAudioPCMBuffer(pcmFormat: AVAudioFormat(standardFormatWithSampleRate: 48_000, channels: 2)!, frameCapacity: 4800)!
    pcm.frameLength = 4800
    for channel in 0..<2 { memset(pcm.floatChannelData![channel], 0, 4800 * 4) }
    system.enqueue(pcm, hostSeconds: monotonic())

    let failed = try writer("microphone", "start-failed")
    startError = failure("synthetic start failure")
    let rejected = await startMicrophone("input", failed, meeting: true, using: startup)
    try require(rejected.0 == nil && rejected.2 != nil && sessions.last?.stops == 1
        && events.last?["stage"] as? String == "start_bluetooth_capture_session", "start failure")
    startError = nil; routeUID = "other"
    let misrouted = await startMicrophone("input", failed, meeting: true, using: startup)
    try require(misrouted.0 == nil && sessions.last?.stops == 1, "wrong route accepted at startup")
    let missing = await startMicrophone("absent", failed, meeting: true, using: startup)
    try require(missing.0 == nil && sessions.count == 2, "missing device opened a session")
    passed.append("bluetooth_startup_failures")

    routeUID = "input"
    for attempt in 1...2 {
        let track = try writer("microphone", "repeat-\(attempt)")
        let started = await startMicrophone("input", track, meeting: true, using: startup)
        try require(started.0?.backend == "av_capture_session" && started.1 == "input" && sessions.last?.starts == 1
            && inspected.last == 2 && events.last?["event"] as? String == "microphone_device_bound", "repeated start")
        try require(track.health(at: monotonic())["first_buffer_ready"] as? Bool == false, "start alone reported ready")
        started.0?.stop()
        try require(sessions.last?.stops == 1, "session not stopped")
    }
    passed.append("bluetooth_repeated_startup")

    let unplugged = try writer("microphone", "disconnect")
    let live = await startMicrophone("input", unplugged, meeting: true, using: startup)
    try deliver(unplugged, fixed)
    checkMicrophoneRoute(live.0, requested: "input", writer: unplugged)
    try require(unplugged.snapshot().terminal == nil, "healthy route failed")
    sessions.last?.liveUID = nil
    checkMicrophoneRoute(live.0, requested: "input", writer: unplugged)
    try deliver(unplugged, fixed, offset: 0.1)
    let unpluggedReport = try unplugged.report()
    try require(unpluggedReport["writtenFrameCount"] as? Int64 == 4800 && unpluggedReport["terminal_code"] as? String == "disconnected"
        && failures.contains { $0["trigger"] as? String == "device_readback" && $0["backend"] as? String == "av_capture_session" }, "disconnect")
    passed.append("bluetooth_disconnect")

    system.enqueue(pcm, hostSeconds: monotonic())
    let policy = CaptureRunPolicy(maximum: nil, origin: origin, started: clockSample())
    try require(system.snapshot().terminal == nil && policy.sourceStopReason([unplugged, system]) == nil, "system track stopped")
    let systemReport = try system.report()
    try require(systemReport["writtenFrameCount"] as? Int64 == 9600 && systemReport["terminal_code"] is NSNull, "system audio lost")
    passed.append("bluetooth_system_preserved")
    return passed
}
// Events and the Stop control of one capture run against stand-in sources.
final class CaptureProbe: @unchecked Sendable {
    private let lock = NSLock(); private var events: [[String: Any]] = []; private var flag: StopFlag?
    var onEvent: (([String: Any], CaptureProbe) -> Void)?
    func listen(_ stop: StopFlag) { lock.lock(); flag = stop; lock.unlock() }
    func stop() { lock.lock(); let current = flag; lock.unlock(); current?.stop() }
    func send(_ event: [String: Any]) { lock.lock(); events.append(event); lock.unlock(); onEvent?(event, self) }
    func all() -> [[String: Any]] { lock.lock(); defer { lock.unlock() }; return events }
    func named(_ name: String) -> [[String: Any]] { all().filter { $0["event"] as? String == name } }
    func index(_ name: String) -> Int? { all().firstIndex { $0["event"] as? String == name } }
    func stopped() -> Bool { lock.lock(); defer { lock.unlock() }; return flag?.requested() != nil }
}
// Delivers silent audio every 50 ms until cancelled.
final class SyntheticFeed: @unchecked Sendable {
    private let lock = NSLock(); private var timer: DispatchSourceTimer?
    func start(_ deliver: @escaping () -> Void) {
        let source = DispatchSource.makeTimerSource(queue: DispatchQueue(label: "jesinia.test.feed"))
        source.schedule(deadline: .now(), repeating: 0.05); source.setEventHandler(handler: deliver)
        lock.lock(); timer = source; lock.unlock(); source.resume()
    }
    func cancel() { lock.lock(); timer?.cancel(); timer = nil; lock.unlock() }
}
func captureStartupSelfTest(_ directory: URL) async throws -> [String] {
    var passed: [String] = []
    func require(_ condition: Bool, _ name: String) throws { guard condition else { throw failure("capture startup: " + name) } }
    let fixed = AudioStreamBasicDescription(mSampleRate: 48_000, mFormatID: kAudioFormatLinearPCM,
        mFormatFlags: kAudioFormatFlagIsFloat | kAudioFormatFlagIsPacked, mBytesPerPacket: 4, mFramesPerPacket: 1,
        mBytesPerFrame: 4, mChannelsPerFrame: 1, mBitsPerChannel: 32, mReserved: 0)
    let microphoneSample = try syntheticSample(fixed, frames: 2400)
    func speak(_ writer: TrackWriter, _ uid: String = "input") {
        deliverSessionSample(microphoneSample, deliveredUID: uid, requiredUID: uid, hostSeconds: monotonic(), writer: writer)
    }
    func wait(_ condition: () -> Bool) async throws -> Bool {
        let deadline = monotonic() + 5
        while !condition() && monotonic() < deadline { try await Task.sleep(nanoseconds: 10_000_000) }
        return condition()
    }

    func listed(_ id: AudioDeviceID, _ uid: String, isDefault: Bool = false, name: String? = nil) -> [String: Any] {
        ["device_id": id, "uid": uid, "name": name ?? ("Synthetic " + uid), "is_default": isDefault]
    }
    struct Run { let folder: URL; let report: [String: Any]; let probe: CaptureProbe; let seconds: Double }
    final class Sources: @unchecked Sendable {
        var session: FakeSessionMicrophone?; var writer: TrackWriter?; var systemStops = 0
        var opened: [String] = []
        var backup: FakeSessionMicrophone?; var backupStarts = 0; var preferredStopsAtBackup = -1; var probe: CaptureProbe?
        let microphoneFeed = SyntheticFeed(); let systemFeed = SyntheticFeed()
        let gate = DispatchSemaphore(value: 0)
    }
    func run(_ name: String, sources: Sources, microphone: Bool = true, system: Bool = true, dictation: Bool = false,
             onStart: ((TrackWriter) throws -> Void)? = nil, onStop: (() -> Void)? = nil,
             configure: (inout CaptureEnvironment) -> Void = { _ in },
             backup: String? = nil, onBackup: ((TrackWriter) throws -> Void)? = nil,
             stopWhen: @escaping ([String: Any], CaptureProbe) -> Bool) async throws -> Run {
        let folder = directory.appendingPathComponent(name)
        let probe = CaptureProbe()
        sources.probe = probe
        probe.onEvent = { event, probe in if stopWhen(event, probe) { probe.stop() } }
        var environment = CaptureEnvironment()
        environment.microphone.devices = { [listed(4, "unconfigured", isDefault: true), listed(3, "backup"), listed(2, "input")] }
        environment.microphone.traits = { _ in InputTraits(transport: kAudioDeviceTransportTypeBluetooth, channels: 1) }
        environment.microphone.permission = { true }
        func open(_ path: String, _ uid: String, _ writer: TrackWriter) -> FakeSessionMicrophone {
            sources.opened.append(path + ":" + uid)
            let session = FakeSessionMicrophone(uid: uid)
            if uid == "backup" {
                sources.backupStarts += 1; sources.preferredStopsAtBackup = sources.session?.stops ?? 0; sources.backup = session
                session.onStart = { try onBackup?(writer) }
                session.onStop = { sources.microphoneFeed.cancel() }
                return session
            }
            session.onStart = { try onStart?(writer) }
            session.onStop = { sources.microphoneFeed.cancel(); onStop?() }
            sources.session = session; sources.writer = writer
            return session
        }
        environment.microphone.directSession = { open("direct", $0, $1) }
        environment.microphone.engine = { uid, _, writer, _, _, _ in
            let session = open("engine", uid, writer)
            try session.start()
            return (.captureSession(session), uid)
        }
        environment.startSystem = { writer, _ in
            let buffer = AVAudioPCMBuffer(pcmFormat: AVAudioFormat(standardFormatWithSampleRate: 48_000, channels: 1)!, frameCapacity: 2400)!
            buffer.frameLength = 2400; memset(buffer.floatChannelData![0], 0, 9600)
            sources.systemFeed.start { writer.enqueue(buffer, hostSeconds: monotonic()) }
            return (LiveSystem(stop: { sources.systemStops += 1; sources.systemFeed.cancel() }), nil, nil)
        }
        environment.microphoneDenied = { false }
        environment.send = probe.send
        environment.listenForStop = probe.listen
        environment.startupLimit = 0.8; environment.announceLimit = 0.2; environment.heartbeat = 0.1; environment.teardownLimit = 0.4
        configure(&environment)
        // A run that misses its own stop condition ends here and fails its assertions.
        let guardTimer = Task { try await Task.sleep(nanoseconds: 8_000_000_000); probe.stop() }
        defer { guardTimer.cancel(); sources.microphoneFeed.cancel(); sources.systemFeed.cancel() }
        var request: [String: Any] = ["directory": folder.path, "id": name, "system_audio": system, "dictation": dictation,
                                      "duration": ["mode": dictation ? "dictation" : "user_stopped"]]
        if microphone { request["microphone_uid"] = "input" }
        if let backup { request["backup_microphone_uid"] = backup }
        let began = monotonic()
        _ = try await record(request, using: environment)
        let seconds = monotonic() - began
        let data = try Data(contentsOf: folder.appendingPathComponent("meeting-recording-metadata.json"))
        guard let report = try JSONSerialization.jsonObject(with: data) as? [String: Any] else { throw failure("unreadable report") }
        return Run(folder: folder, report: report, probe: probe, seconds: seconds)
    }
    func track(_ run: Run, _ source: String) -> [String: Any] { (run.report["sourceAlignment"] as? [String: Any])?[source] as? [String: Any] ?? [:] }
    func frames(_ run: Run, _ source: String) -> Int64 { (try? AVAudioFile(forReading: run.folder.appendingPathComponent(source + "-raw.caf")).length) ?? 0 }
    func written(_ run: Run, _ source: String) -> Int { track(run, source)["writtenFrameCount"] as? Int ?? -1 }
    func health(_ run: Run, _ source: String, _ code: String) -> [String: Any]? {
        (run.report["health_events"] as? [[String: Any]])?.first { $0["source"] as? String == source && $0["code"] as? String == code }
    }
    func systemSaved(_ run: Run) -> Bool { written(run, "system") > 0 && frames(run, "system") > 0 && track(run, "system")["terminal_code"] is NSNull }
    func announcedBeforeFinalizing(_ run: Run) -> Bool {
        guard let started = run.probe.index("capture_started"), let finalizing = run.probe.index("capture_finalizing") else { return false }
        return started < finalizing && run.probe.named("capture_started").count == 1
    }
    func afterHealth(_ trigger: @escaping ([String: Any]) -> Bool) -> ([String: Any], CaptureProbe) -> Bool {
        { event, probe in event["event"] as? String == "health" && probe.all().contains(where: trigger) }
    }
    func failed(_ code: String) -> ([String: Any]) -> Bool { { $0["event"] as? String == "capture_health" && $0["source"] as? String == "microphone" && $0["code"] as? String == code } }
    // Signals a blocked start and checks that its late result changes nothing.
    func releaseLate(_ sources: Sources, _ run: Run, _ name: String) async throws {
        let size = frames(run, "microphone"); let events = run.probe.all().count
        sources.gate.signal()
        try require(try await wait { sources.session?.stops == 1 }, name + ": late session not stopped")
        if let writer = sources.writer { speak(writer) }
        try await Task.sleep(nanoseconds: 100_000_000)
        try require(frames(run, "microphone") == size && run.probe.all().count == events, name + ": late startup changed the capture")
    }

    // Startup that never returns: heartbeats and system audio continue past the limit.
    var sources = Sources()
    var result = try await run("blocked", sources: sources, onStart: { [gate = sources.gate] _ in gate.wait() },
                               stopWhen: afterHealth(failed("startup_failed")))
    let firstHealth = result.probe.index("health"); let timeout = result.probe.all().firstIndex(where: failed("startup_failed"))
    try require(firstHealth != nil && timeout != nil && firstHealth! < timeout!, "blocked: no heartbeat while starting")
    try require(health(result, "microphone", "startup_failed")?["trigger"] as? String == "startup_timeout"
        && track(result, "microphone")["terminal_code"] as? String == "startup_failed" && written(result, "microphone") == 0
        && result.report["effectiveMicrophoneUID"] is NSNull && result.report["stop_reason"] as? String == "user_stop"
        && systemSaved(result) && sources.systemStops == 1 && announcedBeforeFinalizing(result), "blocked: \(result.report)")
    try require(result.probe.named("capture_started").first?["effective_microphone_uid"] is NSNull, "blocked: invented device")
    try await releaseLate(sources, result, "blocked")
    passed.append("startup_blocked_timeout")

    sources = Sources()
    result = try await run("stop-during-startup", sources: sources, onStart: { [gate = sources.gate] _ in gate.wait() },
                           configure: { $0.startupLimit = 30 }, stopWhen: { event, _ in event["event"] as? String == "health" })
    try require(result.seconds < 3 && health(result, "microphone", "startup_failed")?["trigger"] as? String == "stopped_during_startup"
        && written(result, "microphone") == 0 && systemSaved(result) && announcedBeforeFinalizing(result)
        && result.report["stop_reason"] as? String == "user_stop", "stop during startup: \(result.report)")
    try await releaseLate(sources, result, "stop during startup")
    passed.append("startup_stop")

    sources = Sources()
    result = try await run("delayed-success", sources: sources, onStart: { [sources] writer in
        Thread.sleep(forTimeInterval: 0.5); sources.microphoneFeed.start { speak(writer) }
    }, configure: { [sources] environment in
        environment.microphone.devices = {
            let started = sources.probe?.index("microphone_started") != nil
            return [listed(2, "input", name: started ? "Renamed synthetic input" : "Synthetic input")]
        }
    }, stopWhen: afterHealth { ($0["microphone"] as? [String: Any])?["first_buffer_ready"] as? Bool == true })
    let offset = track(result, "microphone")["startOffsetMs"] as? Int ?? -1
    try require(result.probe.named("microphone_started").first?["effective_microphone_uid"] as? String == "input"
        && result.probe.named("microphone_started").first?["effective_microphone_name"] as? String == "Synthetic input"
        && result.report["effectiveMicrophoneName"] as? String == "Synthetic input"
        && result.report["effectiveMicrophoneUID"] as? String == "input" && offset >= 450 && offset < 3000
        && written(result, "microphone") > 0 && frames(result, "microphone") > 0
        && track(result, "microphone")["terminal_code"] is NSNull && systemSaved(result)
        && sources.session?.stops == 1, "delayed success: \(result.report)")
    passed.append("startup_delayed_success")

    sources = Sources()
    result = try await run("delayed-failure", sources: sources, onStart: { _ in
        Thread.sleep(forTimeInterval: 0.4); throw failure("synthetic delayed failure")
    }, stopWhen: afterHealth(failed("startup_failed")))
    try require(result.probe.named("source_failed").count == 1 && written(result, "microphone") == 0
        && (result.report["errors"] as? [String])?.contains { $0.contains("synthetic delayed failure") } == true
        && systemSaved(result) && result.report["stop_reason"] as? String == "user_stop", "delayed failure: \(result.report)")
    passed.append("startup_delayed_failure")

    sources = Sources()
    result = try await run("empty", sources: sources, stopWhen: afterHealth(failed("stalled")))
    try require(health(result, "microphone", "stalled")?["trigger"] as? String == "no_first_buffer"
        && written(result, "microphone") == 0 && result.report["effectiveMicrophoneUID"] as? String == "input"
        && systemSaved(result) && sources.session?.stops == 1, "empty startup: \(result.report)")
    passed.append("startup_empty")

    sources = Sources()
    result = try await run("nothing", sources: sources, system: false, onStart: { [gate = sources.gate] _ in gate.wait() },
                           stopWhen: { _, _ in false })
    try require(result.report["stop_reason"] as? String == "sources_unavailable" && result.seconds < 4
        && written(result, "microphone") == 0 && announcedBeforeFinalizing(result), "no usable source: \(result.report)")
    try await releaseLate(sources, result, "no usable source")
    passed.append("startup_no_source")

    sources = Sources()
    result = try await run("written-then-blocked", sources: sources, onStart: { [gate = sources.gate] writer in
        for _ in 0..<3 { speak(writer); Thread.sleep(forTimeInterval: 0.05) }
        gate.wait()
    }, stopWhen: afterHealth { ($0["microphone"] as? [String: Any])?["first_buffer_ready"] as? Bool == true })
    try require(written(result, "microphone") == 7200 && frames(result, "microphone") == 7200
        && track(result, "microphone")["terminal_code"] is NSNull && systemSaved(result), "audio before start returned: \(result.report)")
    try await releaseLate(sources, result, "written then blocked")
    passed.append("startup_saved_audio_survives")

    sources = Sources()
    result = try await run("slow-permission", sources: sources, onStart: { [sources] writer in sources.microphoneFeed.start { speak(writer) } },
                           configure: { $0.microphone.permission = { try? await Task.sleep(nanoseconds: 1_200_000_000); return true } },
                           stopWhen: afterHealth { ($0["microphone"] as? [String: Any])?["first_buffer_ready"] as? Bool == true })
    try require(written(result, "microphone") > 0 && track(result, "microphone")["terminal_code"] is NSNull, "permission wait counted: \(result.report)")
    passed.append("startup_permission_wait")

    final class Flag: @unchecked Sendable { var released = false; var finished = false }
    sources = Sources()
    var flag = Flag()
    result = try await run("blocked-system", sources: sources, onStart: { [sources] writer in sources.microphoneFeed.start { speak(writer) } },
                           configure: { [sources, flag] environment in
        environment.startSystem = { _, _ in
            while !flag.released { try? await Task.sleep(nanoseconds: 10_000_000) }
            return (LiveSystem(stop: { sources.systemStops += 1 }), nil, nil)
        }
    }, stopWhen: afterHealth { $0["event"] as? String == "capture_health" && $0["source"] as? String == "system" })
    try require(track(result, "system")["terminal_code"] as? String == "startup_failed" && written(result, "microphone") > 0
        && track(result, "microphone")["terminal_code"] is NSNull, "blocked system: \(result.report)")
    flag.released = true
    try require(try await wait { sources.systemStops == 1 }, "late system stream not stopped")
    passed.append("startup_blocked_system")

    sources = Sources()
    result = try await run("hanging-stop", sources: sources, onStart: { [sources] writer in sources.microphoneFeed.start { speak(writer) } },
                           onStop: { [gate = sources.gate] in gate.wait() },
                           stopWhen: afterHealth { ($0["microphone"] as? [String: Any])?["first_buffer_ready"] as? Bool == true })
    try require(result.seconds < 3 && health(result, "microphone", "source_stop_failed") != nil
        && written(result, "microphone") > 0 && frames(result, "microphone") > 0 && systemSaved(result), "hanging stop: \(result.report)")
    // That stop stays blocked, so the self-test process also has to exit around it.
    passed.append("startup_bounded_cleanup")

    // Release during a dictation startup. The abandoned startup must not go on to open an engine.
    sources = Sources()
    flag = Flag()
    result = try await run("dictation-release", sources: sources, system: false, dictation: true, configure: { [flag] environment in
        environment.microphone.permission = {
            while !flag.released { try? await Task.sleep(nanoseconds: 10_000_000) }
            defer { flag.finished = true }
            return true
        }
        environment.microphone.traits = { _ in fatalError("an abandoned startup reached the device") }
    }, stopWhen: { event, _ in event["event"] as? String == "capture_started" })
    try require(result.seconds < 4 && written(result, "microphone") == 0 && result.report["stop_reason"] as? String == "user_stop"
        && track(result, "microphone")["terminal_code"] as? String != nil, "dictation release: \(result.report)")
    flag.released = true
    try require(try await wait { flag.finished }, "dictation permission never returned")
    try await Task.sleep(nanoseconds: 100_000_000)
    try require(sources.session == nil && result.probe.named("source_failed").isEmpty, "abandoned dictation startup reported")
    passed.append("startup_dictation_release")

    // A backup that delivers until stopped.
    func deliverBackup(_ sources: Sources) -> (TrackWriter) throws -> Void {
        { writer in sources.microphoneFeed.start { speak(writer, "backup") } }
    }
    let backupReady: ([String: Any], CaptureProbe) -> Bool = { event, probe in
        event["event"] as? String == "health" && probe.named("microphone_started").count + probe.named("capture_started").filter { $0["effective_microphone_uid"] as? String == "backup" }.count > 0
            && (event["microphone"] as? [String: Any])?["first_buffer_ready"] as? Bool == true
    }
    func failover(_ run: Run) -> [String: Any] { run.report["microphoneFailover"] as? [String: Any] ?? [:] }
    func usedBackup(_ run: Run, _ sources: Sources, name: String = "Synthetic backup", systemExpected: Bool = true) -> Bool {
        sources.backupStarts == 1 && run.report["requestedMicrophoneUID"] as? String == "input"
            && run.report["effectiveMicrophoneUID"] as? String == "backup" && run.report["effectiveMicrophoneName"] as? String == name
            && run.report["backupMicrophoneUID"] as? String == "backup" && failover(run)["backup_microphone_uid"] as? String == "backup"
            && health(run, "microphone", "backup_microphone") != nil && health(run, "microphone", "startup_failed") == nil
            && health(run, "microphone", "stalled") == nil && health(run, "microphone", "format_changed") == nil
            && run.probe.named("source_failed").isEmpty && track(run, "microphone")["terminal_code"] is NSNull
            && written(run, "microphone") > 0 && Int(frames(run, "microphone")) >= written(run, "microphone")
            && (systemExpected ? systemSaved(run) : true)
            && sources.backup?.stops == 1 && announcedBeforeFinalizing(run)
    }
    func keptPreferred(_ run: Run, _ sources: Sources) -> Bool {
        sources.backupStarts == 0 && run.report["microphoneFailover"] is NSNull && health(run, "microphone", "backup_microphone") == nil
    }
    func backupRefusedBecause(_ run: Run, _ why: String) -> Bool { (run.report["errors"] as? [String])?.contains { $0.contains(why) } == true }

    sources = Sources()
    result = try await run("backup-missing", sources: sources, configure: {
        $0.microphone.devices = { [listed(4, "unconfigured", isDefault: true), listed(3, "backup")] }
    }, backup: "backup", onBackup: deliverBackup(sources), stopWhen: backupReady)
    try require(usedBackup(result, sources) && failover(result)["primary_stage"] as? String == "enumerate_inputs", "missing preferred: \(result.report)")
    passed.append("backup_missing_preferred")

    sources = Sources()
    result = try await run("backup-blocked", sources: sources, onStart: { [gate = sources.gate] _ in gate.wait() },
                           backup: "backup", onBackup: deliverBackup(sources), stopWhen: backupReady)
    let backupOffset = track(result, "microphone")["startOffsetMs"] as? Int ?? -1
    try require(usedBackup(result, sources) && failover(result)["primary_trigger"] as? String == "startup_timeout" && backupOffset >= 750,
                "blocked preferred: \(result.report)")
    let savedFrames = frames(result, "microphone"); let eventCount = result.probe.all().count
    sources.gate.signal()
    try require(try await wait { sources.session?.stops == 1 }, "late preferred session not stopped")
    if let late = sources.writer, late.neverOpened() == true { speak(late) } else { try require(false, "preferred writer not shut out") }
    try await Task.sleep(nanoseconds: 100_000_000)
    try require(frames(result, "microphone") == savedFrames && result.probe.all().count == eventCount, "late preferred changed the backup track")
    passed.append("backup_blocked_late_success")

    // The preferred input's failure report is still queued when the decision is due.
    sources = Sources()
    result = try await run("backup-queued-report", sources: sources, onStart: { [gate = sources.gate] writer in
        let resume = writer.holdWrites()
        DispatchQueue.global().asyncAfter(deadline: .now() + 1.1, execute: resume)
        gate.wait()
    }, backup: "backup", onBackup: deliverBackup(sources), stopWhen: backupReady)
    try require(usedBackup(result, sources) && failover(result)["primary_trigger"] as? String == "startup_timeout",
                "queued report: \(result.report)")
    sources.gate.signal()
    passed.append("backup_queued_report")

    sources = Sources()
    result = try await run("backup-stalled", sources: sources, backup: "backup", onBackup: deliverBackup(sources), stopWhen: backupReady)
    try require(usedBackup(result, sources) && failover(result)["primary_code"] as? String == "stalled"
        && sources.preferredStopsAtBackup == 1 && sources.session?.stops == 1, "stalled preferred: \(result.report)")
    passed.append("backup_stalled")

    sources = Sources()
    result = try await run("backup-delayed", sources: sources, onStart: { _ in
        Thread.sleep(forTimeInterval: 0.4); throw failure("synthetic delayed failure")
    }, backup: "backup", onBackup: deliverBackup(sources), stopWhen: backupReady)
    try require(usedBackup(result, sources) && failover(result)["primary_message"] as? String == "synthetic delayed failure", "delayed preferred: \(result.report)")
    passed.append("backup_delayed_failure")

    sources = Sources()
    result = try await run("backup-format", sources: sources, onStart: { writer in
        var wrong = fixed; wrong.mSampleRate = 24_000
        deliverSessionSample(try syntheticSample(wrong, frames: 2400), deliveredUID: "input", requiredUID: "input", hostSeconds: monotonic(), writer: writer)
    }, backup: "backup", onBackup: deliverBackup(sources), stopWhen: backupReady)
    try require(usedBackup(result, sources) && failover(result)["primary_code"] as? String == "format_changed", "rejected format: \(result.report)")
    passed.append("backup_rejected_format")

    // A write already queued when the preferred input fails must land, and rules out the backup.
    sources = Sources()
    result = try await run("backup-queued", sources: sources, onStart: { writer in
        let resume = writer.holdWrites(); speak(writer)
        DispatchQueue.global().asyncAfter(deadline: .now() + 0.3, execute: resume)
        throw failure("synthetic failure behind a queued write")
    }, backup: "backup", stopWhen: afterHealth(failed("startup_failed")))
    try require(keptPreferred(result, sources) && written(result, "microphone") == 2400 && frames(result, "microphone") == 2400
        && health(result, "microphone", "startup_failed") != nil && systemSaved(result), "queued write: \(result.report)")
    passed.append("backup_queued_write")

    sources = Sources()
    result = try await run("backup-undrained", sources: sources, onStart: { writer in
        // Held past the decision deadline: teardown limit plus half a second.
        let resume = writer.holdWrites(); speak(writer)
        DispatchQueue.global().asyncAfter(deadline: .now() + 2, execute: resume)
        throw failure("synthetic failure behind a stuck write")
    }, backup: "backup", stopWhen: afterHealth(failed("startup_failed")))
    try require(keptPreferred(result, sources) && backupRefusedBecause(result, "could not be shut out")
        && frames(result, "microphone") == 2400, "undrained write: \(result.report)")
    passed.append("backup_undrained_fails_closed")

    sources = Sources()
    result = try await run("backup-stuck-stop", sources: sources, onStop: { [gate = sources.gate] in gate.wait() },
                           backup: "backup", stopWhen: afterHealth(failed("stalled")))
    try require(keptPreferred(result, sources) && backupRefusedBecause(result, "did not stop") && systemSaved(result), "stuck stop: \(result.report)")
    passed.append("backup_stuck_stop_fails_closed")

    sources = Sources()
    result = try await run("backup-stop-starting", sources: sources, onStart: { [gate = sources.gate] _ in gate.wait() },
                           configure: { $0.startupLimit = 30 }, backup: "backup",
                           stopWhen: { event, _ in event["event"] as? String == "health" })
    try require(keptPreferred(result, sources) && systemSaved(result)
        && health(result, "microphone", "startup_failed")?["trigger"] as? String == "stopped_during_startup", "stop while starting: \(result.report)")
    sources.gate.signal()
    passed.append("backup_stop_during_startup")

    sources = Sources()
    result = try await run("backup-stop-fencing", sources: sources, onStop: { [sources] in
        sources.probe?.stop(); Thread.sleep(forTimeInterval: 0.2)
    }, backup: "backup", stopWhen: { _, _ in false })
    try require(keptPreferred(result, sources) && health(result, "microphone", "stalled") != nil
        && result.report["stop_reason"] as? String == "user_stop" && systemSaved(result), "stop while shutting out: \(result.report)")
    passed.append("backup_stop_race")

    sources = Sources()
    result = try await run("backup-both-fail", sources: sources, system: false,
                           onStart: { _ in throw failure("synthetic preferred failure") }, backup: "backup",
                           onBackup: { _ in throw failure("synthetic backup failure") }, stopWhen: { _, _ in false })
    try require(sources.backupStarts == 1 && result.report["stop_reason"] as? String == "sources_unavailable"
        && result.report["effectiveMicrophoneUID"] is NSNull && written(result, "microphone") == 0
        && failover(result)["primary_message"] as? String == "synthetic preferred failure"
        && health(result, "microphone", "startup_failed") != nil
        && backupRefusedBecause(result, "synthetic backup failure"), "both fail: \(result.report)")
    passed.append("backup_both_fail")

    sources = Sources()
    result = try await run("backup-after-audio", sources: sources, onStart: { [sources] writer in
        speak(writer)
        DispatchQueue.global().asyncAfter(deadline: .now() + 0.3) { sources.session?.liveUID = nil }
    }, backup: "backup", stopWhen: afterHealth(failed("disconnected")))
    try require(keptPreferred(result, sources) && written(result, "microphone") == 2400 && frames(result, "microphone") == 2400
        && track(result, "microphone")["terminal_code"] as? String == "disconnected", "failover after audio: \(result.report)")
    passed.append("backup_refused_after_audio")

    sources = Sources()
    result = try await run("backup-denied", sources: sources, configure: {
        $0.microphone.permission = { false }; $0.microphoneDenied = { true }
    }, backup: "backup", stopWhen: afterHealth(failed("permission_denied")))
    try require(keptPreferred(result, sources) && sources.session == nil && systemSaved(result), "permission denied: \(result.report)")
    passed.append("backup_refused_permission")

    sources = Sources()
    result = try await run("backup-enumeration", sources: sources, configure: {
        $0.microphone.devices = { throw failure("synthetic enumeration failure") }
    }, backup: "backup", stopWhen: afterHealth(failed("startup_failed")))
    try require(keptPreferred(result, sources) && systemSaved(result), "shared failure: \(result.report)")
    passed.append("backup_refused_shared_failure")

    sources = Sources()
    result = try await run("backup-write-failure", sources: sources, onStart: { writer in
        try FileManager.default.createDirectory(at: writer.path, withIntermediateDirectories: false)
        speak(writer)
    }, backup: "backup", stopWhen: afterHealth(failed("write_failed")))
    try require(keptPreferred(result, sources) && systemSaved(result), "write failure: \(result.report)")
    passed.append("backup_refused_write_failure")

    // Each input takes the path its own capabilities select, whatever the other one is or where it is listed.
    for (preferredDirect, fallbackDirect) in [(true, true), (true, false), (false, true), (false, false)] {
        for preferredFirst in [true, false] {
            sources = Sources()
            let name = "paths-\(preferredDirect)-\(fallbackDirect)-\(preferredFirst)"
            result = try await run(name, sources: sources, onStart: { _ in throw failure("synthetic failure") }, configure: {
                let pair = [listed(2, "input", name: "Shared name"), listed(3, "backup", name: "Shared name")]
                let inputs = [listed(4, "unconfigured", isDefault: true)] + (preferredFirst ? pair : pair.reversed())
                $0.microphone.devices = { inputs }
                $0.microphone.traits = { id in
                    (id == 2 ? preferredDirect : fallbackDirect) ? InputTraits(transport: kAudioDeviceTransportTypeBluetooth, channels: 1)
                        : InputTraits(transport: kAudioDeviceTransportTypeUSB, channels: 2)
                }
            }, backup: "backup", onBackup: deliverBackup(sources), stopWhen: backupReady)
            try require(usedBackup(result, sources, name: "Shared name") && sources.opened == [
                (preferredDirect ? "direct" : "engine") + ":input", (fallbackDirect ? "direct" : "engine") + ":backup",
            ], name + ": \(sources.opened) \(result.report)")
        }
    }
    passed.append("backup_capability_paths")

    sources = Sources()
    result = try await run("backup-fails-system-continues", sources: sources, onStart: { _ in throw failure("synthetic preferred failure") },
                           backup: "backup", onBackup: { _ in throw failure("synthetic backup failure") },
                           stopWhen: { event, probe in
        // Several heartbeats after both inputs have failed.
        event["event"] as? String == "health" && probe.all().contains(where: failed("startup_failed"))
            && probe.named("health").count >= 8
    })
    try require(result.report["stop_reason"] as? String == "user_stop" && sources.backupStarts == 1 && systemSaved(result)
        && sources.opened == ["direct:input", "direct:backup"] && track(result, "microphone")["terminal_code"] as? String == "startup_failed"
        && health(result, "microphone", "backup_microphone") != nil && health(result, "microphone", "startup_failed") != nil
        && backupRefusedBecause(result, "synthetic backup failure") && written(result, "microphone") == 0, "fallback failure: \(result.report)")
    passed.append("backup_failure_keeps_system")

    sources = Sources()
    result = try await run("backup-absent", sources: sources, onStart: { _ in throw failure("synthetic preferred failure") }, configure: {
        $0.microphone.devices = { [listed(4, "unconfigured", isDefault: true), listed(2, "input")] }
    }, backup: "backup", stopWhen: afterHealth(failed("startup_failed")))
    try require(sources.opened == ["direct:input"] && systemSaved(result) && result.report["effectiveMicrophoneUID"] is NSNull
        && backupRefusedBecause(result, "unavailable"), "implicit default used: \(sources.opened) \(result.report)")
    passed.append("backup_no_default")

    // The engine's readback decision: a matching number alone does not identify the input.
    try require(try boundInputUID(selected: "input", device: 2, status: noErr, boundDevice: 2, boundUID: "input") == "input", "matching input rejected")
    for (status, bound, uid) in [(noErr, AudioDeviceID(2), String?.none), (noErr, 2, ""), (noErr, 2, "backup"),
                                 (noErr, 3, "input"), (kAudioHardwareBadDeviceError, 2, "input")] {
        var accepted = true
        do { _ = try boundInputUID(selected: "input", device: 2, status: status, boundDevice: bound, boundUID: uid) } catch { accepted = false }
        try require(!accepted, "accepted bound device \(bound) uid \(uid ?? "missing") status \(status)")
    }
    // The same rejection on either selection, through the capture loop.
    for (name, changed) in [("uid-preferred", "input"), ("uid-backup", "backup")] {
        sources = Sources()
        result = try await run(name, sources: sources, configure: { environment in
            environment.microphone.traits = { _ in InputTraits(transport: kAudioDeviceTransportTypeUSB, channels: 1) }
            let open = environment.microphone.engine
            environment.microphone.engine = { uid, device, writer, details, stage, send in
                _ = try boundInputUID(selected: uid, device: device, status: noErr, boundDevice: device,
                                      boundUID: uid == changed ? "replaced" : uid)
                if uid == "input" { sources.opened.append("engine:input"); throw failure("synthetic preferred failure") }
                return try open(uid, device, writer, &details, &stage, send)
            }
        }, backup: "backup", onBackup: deliverBackup(sources), stopWhen: { event, probe in
            changed == "input" ? backupReady(event, probe) : afterHealth(failed("startup_failed"))(event, probe)
        })
        if changed == "input" {
            try require(usedBackup(result, sources) && failover(result)["primary_message"] as? String == "Effective microphone differs from selected input"
                && sources.opened == ["engine:backup"], name + ": \(result.report)")
        } else {
            try require(written(result, "microphone") == 0 && result.report["effectiveMicrophoneUID"] is NSNull && systemSaved(result)
                && sources.backupStarts == 0 && sources.opened == ["engine:input"]
                && failover(result)["backup_microphone_uid"] as? String == "backup"
                && backupRefusedBecause(result, "differs from selected input"), name + ": \(result.report)")
        }
    }
    passed.append("engine_bound_uid")

    // The route is still read back after startup, against the input that actually started.
    sources = Sources()
    result = try await run("backup-route-lost", sources: sources, onStart: { _ in throw failure("synthetic preferred failure") },
                           backup: "backup", onBackup: { [sources] writer in
        speak(writer, "backup")
        DispatchQueue.global().asyncAfter(deadline: .now() + 0.3) { sources.backup?.liveUID = "replaced" }
    }, stopWhen: afterHealth(failed("disconnected")))
    try require(sources.backupStarts == 1 && written(result, "microphone") == 2400 && frames(result, "microphone") == 2400
        && track(result, "microphone")["terminal_code"] as? String == "disconnected"
        && health(result, "microphone", "disconnected")?["observed_microphone_uid"] as? String == "replaced"
        && health(result, "microphone", "disconnected")?["requested_microphone_uid"] as? String == "backup"
        && systemSaved(result), "backup route lost: \(result.report)")
    passed.append("backup_route_validation")

    // Dictation uses its configured backup only at startup; each hold prefers the primary again.
    sources = Sources()
    result = try await run("backup-dictation-missing", sources: sources, system: false, dictation: true, configure: {
        $0.microphone.devices = { [listed(4, "unconfigured", isDefault: true), listed(3, "backup")] }
    }, backup: "backup", onBackup: deliverBackup(sources), stopWhen: backupReady)
    try require(usedBackup(result, sources, systemExpected: false)
        && (result.report["errors"] as? [String])?.isEmpty == true
        && result.report["stop_reason"] as? String == "user_stop"
        && track(result, "microphone")["terminal_code"] is NSNull, "dictation missing preferred: \(result.report)")
    passed.append("backup_dictation_missing_preferred")

    sources = Sources()
    result = try await run("backup-dictation-start-failed", sources: sources, system: false, dictation: true,
                           onStart: { _ in throw failure("synthetic failing primary") },
                           backup: "backup", onBackup: deliverBackup(sources), stopWhen: backupReady)
    try require(usedBackup(result, sources, systemExpected: false)
        && failover(result)["primary_message"] as? String == "synthetic failing primary"
        && (result.report["errors"] as? [String])?.isEmpty == true, "dictation failed start: \(result.report)")
    passed.append("backup_dictation_failed_start")

    sources = Sources()
    result = try await run("backup-dictation-neither", sources: sources, system: false, dictation: true,
                           configure: { $0.microphone.devices = { [listed(4, "unconfigured", isDefault: true)] } },
                           backup: "backup", stopWhen: { _, _ in false })
    try require(sources.backupStarts == 0 && result.report["effectiveMicrophoneUID"] is NSNull
        && written(result, "microphone") == 0 && result.report["stop_reason"] as? String == "sources_unavailable"
        && failover(result)["backup_microphone_uid"] as? String == "backup"
        && health(result, "microphone", "backup_microphone") != nil
        && health(result, "microphone", "startup_failed") != nil, "dictation neither input: \(result.report)")
    passed.append("backup_dictation_neither")

    sources = Sources()
    result = try await run("backup-dictation-both-fail", sources: sources, system: false, dictation: true,
                           onStart: { _ in throw failure("synthetic preferred failure") }, backup: "backup",
                           onBackup: { _ in throw failure("synthetic backup failure") }, stopWhen: { _, _ in false })
    try require(sources.backupStarts == 1 && result.report["effectiveMicrophoneUID"] is NSNull
        && written(result, "microphone") == 0 && result.report["stop_reason"] as? String == "sources_unavailable"
        && failover(result)["backup_microphone_uid"] as? String == "backup"
        && health(result, "microphone", "backup_microphone") != nil
        && backupRefusedBecause(result, "synthetic backup failure"), "dictation both fail: \(result.report)")
    passed.append("backup_dictation_both_fail")

    sources = Sources()
    result = try await run("backup-dictation-primary-returned", sources: sources, system: false, dictation: true,
                           onStart: { [sources] writer in sources.microphoneFeed.start { speak(writer) } },
                           backup: "backup", onBackup: deliverBackup(sources),
                           stopWhen: afterHealth { ($0["microphone"] as? [String: Any])?["first_buffer_ready"] as? Bool == true })
    try require(keptPreferred(result, sources) && result.report["requestedMicrophoneUID"] as? String == "input"
        && result.report["effectiveMicrophoneUID"] as? String == "input"
        && result.report["backupMicrophoneUID"] as? String == "backup"
        && written(result, "microphone") > 0 && frames(result, "microphone") > 0
        && track(result, "microphone")["terminal_code"] is NSNull
        && (result.report["errors"] as? [String])?.isEmpty == true
        && sources.opened == ["engine:input"], "dictation preferred returned: \(result.report)")
    passed.append("backup_dictation_primary_returned")

    sources = Sources()
    result = try await run("backup-dictation-after-audio", sources: sources, system: false, dictation: true,
                           onStart: { [sources] writer in
        speak(writer)
        DispatchQueue.global().asyncAfter(deadline: .now() + 0.3) { sources.session?.liveUID = nil }
    }, backup: "backup", onBackup: deliverBackup(sources), stopWhen: afterHealth(failed("disconnected")))
    try require(keptPreferred(result, sources) && written(result, "microphone") == 2400 && frames(result, "microphone") == 2400
        && track(result, "microphone")["terminal_code"] as? String == "disconnected",
        "dictation backup after audio: \(result.report)")
    passed.append("backup_dictation_no_midstream_switch")

    sources = Sources()
    result = try await run("backup-same", sources: sources, system: false,
                           onStart: { _ in throw failure("synthetic failure") }, backup: "input", stopWhen: { _, _ in false })
    try require(keptPreferred(result, sources) && result.report["backupMicrophoneUID"] is NSNull, "same input retried: \(result.report)")
    passed.append("backup_same_input_ignored")
    return passed
}
func captureHealthSelfTest(_ directory: URL) async throws -> [String: Any] {
    let rate = 16_000.0
    let now = monotonic()
    let started = ClockSample(awake: now, sleepOffset: 10)
    let open = try CaptureRunPolicy.maximum(from: ["duration": ["mode": "user_stopped"]], dictation: false)
    let timed = try CaptureRunPolicy.maximum(from: ["duration": ["mode": "timed", "maximum_seconds": 5]], dictation: false)
    let hold = try CaptureRunPolicy.maximum(from: ["duration": ["mode": "dictation"]], dictation: true)
    var policy = CaptureRunPolicy(maximum: open, origin: now, started: started)
    let finite = CaptureRunPolicy(maximum: timed, origin: now, started: started)
    let dictation = CaptureRunPolicy(maximum: hold, origin: now, started: started)
    let legacy = try CaptureRunPolicy.maximum(from: ["maximum_seconds": 7], dictation: false)
    guard !policy.timeLimitReached(at: now + 7201), !finite.timeLimitReached(at: now + 4),
          finite.timeLimitReached(at: now + 5), dictation.timeLimitReached(at: now + 120),
          !dictation.timeLimitReached(at: now + 119), legacy == 7,
          abs(captureFrameDelta(host: 8201, first: 1000, rate: rate, timeline: 7201 * 16000)) < 1 else {
        throw failure("unexpected duration or continuous timestamp decision")
    }
    let stop = StopFlag(); stop.stop(at: now + 7201); stop.stop(reason: "controller_disconnected")
    guard stop.requested()?.reason == "user_stop", stop.requested()?.time == now + 7201 else { throw failure("Stop was not retained") }
    guard policy.observe(ClockSample(awake: now + 10, sleepOffset: 50)),
          !policy.sourceStalled(at: now + 11, frames: 1, lastWrite: now + 5),
          policy.sourceStalled(at: now + 13, frames: 1, lastWrite: now + 5) else { throw failure("wake grace failed") }

    try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
    let format = AVAudioFormat(standardFormatWithSampleRate: rate, channels: 1)!
    let pcm = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: 1600)!
    pcm.frameLength = pcm.frameCapacity
    memset(pcm.floatChannelData![0], 0, 6400)
    let issues = CaptureHealth(send: { _ in })
    func writer(_ source: String, _ name: String, origin: Double = now, space: CaptureSpace? = nil,
                bytes: Int64 = CaptureFormatLimit.payloadBytes) throws -> TrackWriter {
        let folder = directory.appendingPathComponent(name)
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        return TrackWriter(source: source, directory: folder, origin: origin, space: space, issues: issues, payloadBytes: bytes)
    }
    let jump = try writer("microphone", "jump", origin: now - 7200.1)
    let remaining = try writer("system", "remaining")
    jump.enqueue(pcm, hostSeconds: now)
    jump.enqueue(pcm, hostSeconds: now + 0.1)
    jump.enqueue(pcm, hostSeconds: now + 3600)
    let jumpReport = try jump.report()
    guard jumpReport["timelineFrameCount"] as? Int64 == 3200,
          jumpReport["terminal_code"] as? String == "timestamp_jump",
          (jumpReport["startOffsetMs"] as? Int ?? 0) > 7_200_000,
          policy.sourceStopReason([jump, remaining]) == nil else { throw failure("jump damaged the prefix or stopped the remaining source") }

    let disconnected = try writer("microphone", "disconnect")
    disconnected.enqueue(pcm, hostSeconds: now)
    _ = try disconnected.report()
    disconnected.markFailure("fixture route change", code: "disconnected", details: [
        "trigger": "device_readback", "requested_microphone_uid": "input",
        "observed_microphone_uid": "aggregate", "current_device_status": noErr
    ])
    disconnected.enqueue(pcm, hostSeconds: now + 0.1)
    let disconnectedReport = try disconnected.report()
    remaining.enqueue(pcm, hostSeconds: now)
    remaining.enqueue(pcm, hostSeconds: now + 0.1)
    let remainingReport = try remaining.report()
    guard disconnectedReport["writtenFrameCount"] as? Int64 == 1600,
          remainingReport["writtenFrameCount"] as? Int64 == 3200,
          policy.sourceStopReason([disconnected, remaining]) == nil else {
        throw failure("disconnect suppressed remaining audio")
    }
    let healthData = try JSONSerialization.data(withJSONObject: issues.report())
    let healthEvents = try JSONSerialization.jsonObject(with: healthData) as? [[String: Any]]
    guard let event = healthEvents?.first(where: { $0["code"] as? String == "disconnected" }),
          event["trigger"] as? String == "device_readback",
          event["requested_microphone_uid"] as? String == "input",
          event["observed_microphone_uid"] as? String == "aggregate",
          event["current_device_status"] as? Int == 0,
          event["frames_at_failure"] as? Int == 1600,
          (event["elapsed_ms"] as? Int ?? -1) >= 0 else {
        throw failure("The capture health report lost microphone route evidence")
    }
    policy.retireStalled(remaining, at: now + 15)
    guard policy.sourceStopReason([disconnected, remaining]) == "sources_unavailable",
          remaining.snapshot().terminal == "stalled" else { throw failure("last source stall did not stop capture") }
    let neverStarted = try writer("system", "no-buffers")
    policy.retireStalled(neverStarted, at: now + 22)
    guard neverStarted.snapshot().terminal == "stalled" else { throw failure("first-buffer wait did not expire") }

    let riff = CaptureFormatLimit(bytesPerFrame: 8, sampleRate: 48000)
    guard riff.frames * 8 + 64 * 1024 <= Int64(UInt32.max),
          riff.frames - riff.warningFrames == 2_880_000 else { throw failure("wrong RIFF payload or warning window") }
    let limited = try writer("system", "format", bytes: 12_800)
    for i in 0..<3 { limited.enqueue(pcm, hostSeconds: now + Double(i) / 10) }
    let limitReport = try limited.report()
    let formatCodes = issues.report().compactMap { $0["code"] as? String }
    guard limitReport["timelineFrameCount"] as? Int64 == 3200,
          policy.sourceStopReason([limited]) == "format_limit",
          let warningIndex = formatCodes.firstIndex(of: "format_limit_approaching"),
          let limitIndex = formatCodes.firstIndex(of: "format_limit"), warningIndex < limitIndex else {
        throw failure("format limit failed to warn or preserve the prefix")
    }

    var available: Int64? = CaptureSpace.warningBytes - 1
    var samples = 0
    let space = CaptureSpace { samples += 1; return available }
    guard space.check(issues) == nil,
          issues.report().contains(where: { $0["code"] as? String == "low_disk" }) else { throw failure("low disk warning threshold") }
    let disk = try writer("system", "low-disk", space: space)
    // Leave enough budget for one frame block; the second writer or block must stay outside the reserve.
    available = CaptureSpace.reserveBytes + 7000
    _ = space.sample()
    disk.enqueue(pcm, hostSeconds: now); disk.enqueue(pcm, hostSeconds: now + 0.1)
    let diskReport = try disk.report()
    let byteCount = try FileManager.default.attributesOfItem(atPath: disk.path.path)[.size] as? Int
    guard space.check(issues) == "low_disk", diskReport["timelineFrameCount"] as? Int64 == 1600,
          diskReport["readable"] as? Bool == true, (byteCount ?? 100_000) < 16 * 1024, samples == 2,
          CaptureSpace(readAvailable: { nil }).check(issues) == "disk_check_failed" else {
        throw failure("low disk did not retain a bounded readable prefix")
    }
    let bluetoothChecks = try await bluetoothInputSelfTest(directory.appendingPathComponent("bluetooth"))
    let startupChecks = try await captureStartupSelfTest(directory.appendingPathComponent("startup"))
    return ["duration_crossed_seconds": 7201, "timed_seconds": timed as Any, "dictation_seconds": hold as Any,
            "checks": ["user_stop", "wake_grace", "timestamp_jump", "disconnect", "remaining_source",
                       "stalled", "first_buffer_timeout", "riff_limit", "low_disk", "disk_check_failed"] + bluetoothChecks + startupChecks]
}

func captureSelfTest(_ root: URL) async throws -> [String: Any] {
    let rate = 16000.0
    guard let format = AVAudioFormat(standardFormatWithSampleRate: rate, channels: 1) else { throw failure("No test format") }
    func audio(_ milliseconds: Int) -> AVAudioPCMBuffer { let buffer = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: AVAudioFrameCount(milliseconds * 16))!; buffer.frameLength = buffer.frameCapacity; memset(buffer.floatChannelData![0], 0, Int(buffer.frameLength) * 4); return buffer }
    // Times are milliseconds relative to the key release.
    let release = monotonic()
    func at(_ milliseconds: Int) -> Double { release + Double(milliseconds) / 1000 }
    func writer(_ name: String, dictation: Bool = true) throws -> TrackWriter {
        let directory = root.appendingPathComponent(name); try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        return TrackWriter(source: "microphone", directory: directory, origin: at(-1000), dictation: dictation)
    }
    func feed(_ track: TrackWriter, _ from: Int, _ to: Int) { for start in stride(from: from, to: to, by: 100) { let length = min(100, to - start); track.enqueue(audio(length), hostSeconds: at(start)) } }
    func check(_ name: String, _ track: TrackWriter, errors: Bool, frames: Int? = nil, gaps: Bool = false, unaligned: Bool = false) throws {
        let report = try track.report(); let found = report["errors"] as! [String]; let written = report["writtenFrameCount"] as! Int64; let timeline = report["timelineFrameCount"] as! Int64
        guard found.isEmpty != errors, (report["gaps"] as! [[String: Any]]).isEmpty != gaps else { throw failure("\(name): unexpected report \(report)") }
        if unaligned { guard report["startOffsetMs"] is NSNull else { throw failure("\(name): a recording offset was published for shifted audio \(report)") } }
        if let frames = frames { let file = try AVAudioFile(forReading: track.path); guard abs(file.length - Int64(frames)) <= 2, abs(timeline - Int64(frames)) <= 2, gaps || abs(written - Int64(frames)) <= 2 else { throw failure("\(name): expected \(frames) frames, file \(file.length), report \(report)") } }
    }
    // Capture coverage can end early, arrive late, or have a gap before it resumes.
    let a = try writer("outage"); feed(a, -1000, -750); try await finishCapture(a, cutoff: release); try check("outage", a, errors: true, frames: 4000)
    let b = try writer("late-delivery"); feed(b, -1000, -200)
    let late = Task { try await Task.sleep(nanoseconds: 400_000_000); feed(b, -200, 0) }
    try await finishCapture(b, cutoff: release); try await late.value; try check("late-delivery", b, errors: false, frames: 16000)
    let lateReport = try b.report()
    guard let lastWrite = lateReport["lastBufferWriteRelativeToCutoffSeconds"] as? Double,
          let reported = lateReport["reportRelativeToCutoffSeconds"] as? Double,
          reported >= lastWrite, lastWrite > 0 else { throw failure("missing late buffer timings") }
    let c = try writer("resumed"); feed(c, -1000, -700); feed(c, -300, 100); try await finishCapture(c, cutoff: release); try check("resumed", c, errors: true, frames: 16000, gaps: true)
    let d = try writer("untimed"); for _ in 0..<7 { d.enqueue(audio(100), hostSeconds: nil) }
    let after = Task { for _ in 0..<4 { try await Task.sleep(nanoseconds: 100_000_000); d.enqueue(audio(100), hostSeconds: nil) } }
    try await finishCapture(d, cutoff: release); try await after.value; try check("untimed", d, errors: true)
    let e = try writer("after-release"); feed(e, -1000, -250)
    let next = Task { try await Task.sleep(nanoseconds: 100_000_000); feed(e, 50, 150) }
    try await finishCapture(e, cutoff: release); try await next.value; try check("after-release", e, errors: true, frames: 12000)
    let f = try writer("late-stop"); feed(f, -1010, -10); feed(f, -10, 90); feed(f, 90, 190); try await finishCapture(f, cutoff: release); try check("late-stop", f, errors: false, frames: 16160)
    let g = try writer("meeting", dictation: false); feed(g, -500, 200); let before = monotonic(); try await finishCapture(g, cutoff: nil)
    guard monotonic() - before < 0.5 else { throw failure("meeting: finishing waited") }; try check("meeting", g, errors: false, frames: 11200)
    // An overlap must not hide a later outage.
    let h = try writer("overlap-outage"); feed(h, -1000, -600); feed(h, -670, -570); feed(h, -420, 0); try await finishCapture(h, cutoff: release); try check("overlap-outage", h, errors: true)
    // Buffers straddling the release overlap; the samples captured after it are marked.
    func marked(_ from: Int, _ to: Int) -> AVAudioPCMBuffer { let buffer = audio(to - from); for frame in max(0, -from * 16)..<Int(buffer.frameLength) { buffer.floatChannelData![0][frame] = 0.5 }; return buffer }
    func straddle(_ name: String) async throws -> TrackWriter { let track = try writer(name); feed(track, -1000, -100); track.enqueue(marked(-100, 20), hostSeconds: at(-100)); track.enqueue(marked(-30, 70), hostSeconds: at(-30)); try await finishCapture(track, cutoff: release); return track }
    let i = try await straddle("overlap-tail"); try check("overlap-tail", i, errors: false, frames: 16480)
    let saved = try AVAudioFile(forReading: i.path); let contents = AVAudioPCMBuffer(pcmFormat: saved.processingFormat, frameCapacity: AVAudioFrameCount(saved.length))!; try saved.read(into: contents)
    // One frame of tolerance for each buffer's rounded cut position.
    guard (0..<Int(contents.frameLength)).filter({ contents.floatChannelData![0][$0] != 0 }).count <= 2 else { throw failure("overlap-tail: audio after release was kept") }
    // A track that cannot be trimmed must fail the capture rather than be published.
    let j = try await straddle("trim-failure"); try FileManager.default.createDirectory(at: j.path.deletingPathExtension().appendingPathExtension("trim.caf"), withIntermediateDirectories: false)
    var published = true; do { _ = try j.report() } catch { published = false }
    guard !published else { throw failure("trim-failure: untrimmed track was reported") }
    // Writes past a file size limit can be cut short without an error.
    func limited(_ bytes: Int, _ body: () throws -> Void) throws {
        var old = rlimit(); guard getrlimit(RLIMIT_FSIZE, &old) == 0 else { throw failure("Cannot read file size limit") }
        var small = old; small.rlim_cur = rlim_t(bytes); let handler = signal(SIGXFSZ, SIG_IGN)
        defer { setrlimit(RLIMIT_FSIZE, &old); signal(SIGXFSZ, handler) }
        guard setrlimit(RLIMIT_FSIZE, &small) == 0 else { throw failure("Cannot set file size limit") }
        try body()
    }
    let k = try await straddle("short-trim"); _ = k.health(at: monotonic()); try await Task.sleep(nanoseconds: 200_000_000)
    let original = try Data(contentsOf: k.path).count
    published = true; try limited(69_600) { do { _ = try k.report() } catch { published = false } }
    let kept = try Data(contentsOf: k.path).count
    guard !published, kept >= original else { throw failure("short-trim: shortened track was published") }
    // The limit falls inside the last write, which then comes up short without throwing.
    // Audio stops short of the release so that nothing needs trimming, whatever the rounding.
    let l = try writer("short-write"); try limited(63_000) { feed(l, -1000, -50); Thread.sleep(forTimeInterval: 0.2) }
    try await finishCapture(l, cutoff: release); try check("short-write", l, errors: true, unaligned: true)
    // After a short write, later audio sits at earlier positions, so the track cannot be trimmed.
    let m = try writer("short-write-trim"); try limited(28_000) { m.enqueue(audio(500), hostSeconds: at(-500)); Thread.sleep(forTimeInterval: 0.2) }
    m.enqueue(marked(0, 200), hostSeconds: at(0)); try await finishCapture(m, cutoff: release)
    published = true; do { _ = try m.report() } catch { published = false }
    let source = try AVAudioFile(forReading: m.path); let samples = AVAudioPCMBuffer(pcmFormat: source.processingFormat, frameCapacity: AVAudioFrameCount(source.length))!; try source.read(into: samples)
    guard !published, (0..<Int(samples.frameLength)).filter({ samples.floatChannelData![0][$0] != 0 }).count == 3200 else { throw failure("short-write-trim: misaligned track was published or rewritten") }
    // An empty buffer near the release must not stand in for the missing audio before it.
    let n = try writer("empty-buffer"); feed(n, -1000, -140); let empty = audio(1); empty.frameLength = 0; n.enqueue(empty, hostSeconds: at(-50)); try await finishCapture(n, cutoff: release); try check("empty-buffer", n, errors: true, frames: 13760)
    // Arrival time cannot date untimed audio, so none of it is discarded, however late it comes.
    func nonzero(_ track: TrackWriter) throws -> Int {
        let file = try AVAudioFile(forReading: track.path); let buffer = AVAudioPCMBuffer(pcmFormat: file.processingFormat, frameCapacity: 4096)!
        var count = 0
        while file.framePosition < file.length { try file.read(into: buffer); guard buffer.frameLength > 0 else { break }; count += (0..<Int(buffer.frameLength)).filter({ buffer.floatChannelData![0][$0] != 0 }).count }
        return count
    }
    let o = try writer("late-untimed"); feed(o, -1000, -500); o.enqueue(marked(0, 250), hostSeconds: nil); try await finishCapture(o, cutoff: release)
    o.enqueue(marked(0, 100), hostSeconds: nil); try check("late-untimed", o, errors: true, frames: 13600)
    guard try nonzero(o) == 5600 else { throw failure("late-untimed: audio was discarded") }
    // A timed tail reaching release still cannot place an undated prefix. Both must be kept.
    let p = try writer("untimed-first"); p.enqueue(marked(0, 100), hostSeconds: nil); feed(p, -600, 0); try await finishCapture(p, cutoff: release)
    try check("untimed-first", p, errors: true, frames: 11200, unaligned: true)
    guard try nonzero(p) == 1600 else { throw failure("untimed-first: undated prefix was discarded") }
    // Undated audio must not make the timed audio before the release look out of order.
    let q = try writer("untimed-middle"); feed(q, -1000, -600); q.enqueue(audio(250), hostSeconds: nil); let tone = audio(100); for frame in 0..<1600 { tone.floatChannelData![0][frame] = 0.5 }; q.enqueue(tone, hostSeconds: at(-510)); feed(q, -410, 100); try await finishCapture(q, cutoff: release); try check("untimed-middle", q, errors: true, unaligned: true)
    guard try nonzero(q) == 1600 else { throw failure("untimed-middle: timed audio was discarded") }
    return ["passed": true, "cases": 17]
}
// Exercises the delivery decision with synthetic values. Touches no app, accessibility or clipboard.
func deliverySelfTest() throws -> [String: Any] {
    let release = 1000.0, expiry = release + 10
    func check(_ name: String, refused: Bool, expiresAt: Double? = expiry, frontmost: Bool = true, token: String = "field", now: Double = release + 2) throws {
        let refusal = deliveryRefusal(expiresAt: expiresAt, token: "field", state: TargetState(frontmost: frontmost, token: token), now: now)
        guard (refusal != nil) == refused else { throw failure("\(name): \(refusal ?? "delivery allowed")") }
    }
    try check("in-time", refused: false)
    try check("at-expiry", refused: false, now: expiry)
    try check("expired", refused: true, now: expiry + 0.001)
    try check("slept", refused: true, now: release + 2 + 1800)
    try check("no-release", refused: true, expiresAt: nil)
    try check("app-switched", refused: true, frontmost: false)
    try check("focus-moved", refused: true, token: "other")
    var clock = release + 2
    do {
        try checkDelivery(expiresAt: expiry, token: "field", state: { clock += 9; return TargetState(frontmost: true, token: "field") }, foreground: { true }, now: { clock })
        throw failure("expired-during-lookup: delivery allowed")
    } catch let error where error.localizedDescription.hasPrefix("Too long") {}
    // The app says it is in front, but another process took over while that reply was outstanding.
    func direct(_ name: String, refused: Bool, switched: Bool) throws {
        var front: pid_t = 7
        var allowed = true
        do {
            try checkDelivery(expiresAt: expiry, token: "field", state: { if switched { front = 8 }; return TargetState(frontmost: true, token: "field") }, foreground: { front == 7 }, now: { release + 2 })
        } catch { allowed = false }
        guard allowed != refused else { throw failure("\(name): delivery \(allowed ? "allowed" : "refused")") }
    }
    try direct("unchanged-after-reply", refused: false, switched: false)
    try direct("switched-after-reply", refused: true, switched: true)
    // The app's reply. Creating an element object queries nothing.
    let element = AXUIElementCreateApplication(getpid())
    let front = try targetState([element, kCFBooleanTrue]), back = try targetState([element, kCFBooleanFalse])
    guard front.frontmost, !back.frontmost, front.token == String(CFHash(element)) else { throw failure("target reply misread") }
    for reply in [[element], [kCFNull!, kCFBooleanTrue!], [element, kCFNull!]] as [[AnyObject]] {
        if (try? targetState(reply)) != nil { throw failure("unusable target reply accepted: \(reply)") }
    }
    // Key-up conversion. Release is at 1001 s awake; `offset` is the total time slept so far.
    func convert(_ name: String, press: (Double, Double), handling: (Double, Double), expect: Double?) throws {
        let up = keyUpEvent(binding: "f6", timestamp: 1001, press: ClockSample(awake: press.0, sleepOffset: press.1), handling: ClockSample(awake: handling.0, sleepOffset: handling.1))
        guard up["released_at"] as? Double == 1001, up["released_continuous"] as? Double == expect else { throw failure("\(name): \(up)") }
    }
    try convert("prompt", press: (1000, 500), handling: (1001.01, 500), expect: 1501)
    try convert("late-handler", press: (1000, 500), handling: (1031, 500), expect: 1501)
    try convert("release-after-handling", press: (1000, 500), handling: (1000.9, 500), expect: nil)
    try convert("slept-between-press-and-release", press: (1000, 0), handling: (1001.01, 1800), expect: nil)
    try convert("slept-before-late-handler", press: (1000, 0), handling: (1001.5, 1800), expect: nil)
    try convert("both-callbacks-after-sleep", press: (1001.5, 1800), handling: (1001.6, 1800), expect: nil)
    let untimed = keyUpEvent(binding: "f6", timestamp: nil, press: ClockSample(awake: 1000, sleepOffset: 0), handling: ClockSample(awake: 1002, sleepOffset: 0))
    guard untimed["released_continuous"] == nil else { throw failure("untimed release: \(untimed)") }
    // The last check before a paste. `before` runs inside the named lookup, so it stands for a
    // change made while that request is outstanding.
    struct Target { var field = FieldState(value: "abcd", selection: CFRange(location: 1, length: 0), focused: true); var frontmost = true; var clock = 1002.0; var fieldReads = 0; var appReads = 0; var foreground = true }
    guard let replacement = TextReplacement(field: Target().field, text: "🎙") else {
        throw failure("Could not construct synthetic text replacement")
    }
    func paste(_ name: String, refused: Bool, start: Double = release + 2, duringApp: (inout Target) -> Void = { _ in }, duringField: (Int, inout Target) -> Void = { _, _ in }, duringForeground: (inout Target) -> Void = { _ in }) throws {
        var target = Target(); target.clock = start
        var allowed = true
        do {
            try checkFieldDelivery(expiresAt: expiry, token: "field", app: { target.appReads += 1; duringApp(&target); return TargetState(frontmost: target.frontmost, token: "field") }, checkField: {
                target.fieldReads += 1
                duringField(target.fieldReads, &target)
                try replacement.checkOriginal(target.field)
            }, foreground: { duringForeground(&target); return target.foreground }, now: { target.clock })
        } catch { allowed = false }
        guard allowed != refused else { throw failure("\(name): paste \(allowed ? "allowed" : "refused")") }
    }
    func field(_ value: String = "abcd", at: Int = 1, focused: Bool? = true) -> FieldState { FieldState(value: value, selection: CFRange(location: at, length: 0), focused: focused) }
    try paste("paste-unchanged", refused: false)
    try paste("paste-focus-unreported", refused: false, duringApp: { $0.field = field(focused: nil) })
    try paste("selection-moved", refused: true, duringApp: { $0.field = field(at: 2) })
    try paste("value-changed", refused: true, duringApp: { $0.field = field("abXd") })
    try paste("field-lost-focus", refused: true, duringApp: { $0.field = field(focused: false) })
    try paste("app-switched-during-field-read", refused: true, duringField: { read, target in if read == 1 { target.frontmost = false; target.field = field(focused: nil) } })
    try paste("slow-last-field-read", refused: true, duringField: { read, target in if read == 2 { target.clock += 0.2 } })
    try paste("app-switched-during-last-field-read", refused: true, duringField: { read, target in if read == 2 { target.frontmost = false; target.field = field(focused: nil) } })
    try paste("slow-last-app-answer", refused: true, duringApp: { if $0.appReads == 2 { $0.clock += 0.2 } })
    try paste("expired-during-field-read", refused: true, start: expiry - 0.01, duringField: { read, target in if read == 2 { target.clock += 0.05 } })
    try paste("switched-after-last-app-reply", refused: true, duringApp: { if $0.appReads == 2 { $0.foreground = false; $0.clock += 0.05 } })
    try paste("slow-foreground-check", refused: true, duringForeground: { $0.clock += 0.2 })
    let unreported = AXValueCreate(.cfRange, [CFRange(location: 2, length: 1)])!
    let read = fieldState(["abcd" as CFString, unreported, kCFBooleanTrue])
    guard read.value == "abcd", read.selection?.location == 2, read.selection?.length == 1, read.focused == true, fieldState(["abcd" as CFString, kCFNull, kCFNull]).selection == nil, fieldState(["" as CFString, kCFNull, kCFNull]).selection?.location == 0 else { throw failure("field reply misread") }
    guard verifiedRangeText(nil, length: 0) == nil,
          verifiedRangeText("" as NSString, length: 0) == "",
          verifiedRangeText("😀" as NSString, length: 2) == "😀",
          verifiedRangeText("abc" as NSString, length: 4) == nil else { throw failure("invalid accessibility range text") }
    func directReadback(_ name: String, _ status: AXError, _ expected: AccessibilityInsertion, reads: [FieldState?]) throws {
        var elapsed = 0.0
        var index = 0
        let result = verifyAccessibilityInsertion(status, replacement: replacement, read: {
            defer { index += 1 }
            return reads[min(index, reads.count - 1)]
        }, now: { elapsed }, pause: { elapsed += 0.02 })
        guard result == expected else { throw failure("\(name): wrong direct readback outcome") }
    }
    try directReadback("AX acknowledgement without edit", .success, .useClipboard, reads: [field()])
    try directReadback("AX edit confirmed", .success, .verified, reads: [field("a🎙bcd", at: 3)])
    try directReadback("delayed AX edit confirmed", .success, .verified, reads: [field(), field("a🎙bcd", at: 3)])
    try directReadback("unsupported AX write", .attributeUnsupported, .useClipboard, reads: [nil])
    try directReadback("AX timeout may still deliver", .cannotComplete, .uncertain, reads: [field()])
    try directReadback("AX partial edit", .success, .uncertain, reads: [field("aXbcd", at: 2)])
    try directReadback("AX selection moved", .success, .uncertain, reads: [field(at: 0)])
    try directReadback("AX focus changed", .success, .uncertain, reads: [field(), nil])
    try directReadback("AX readback briefly unavailable", .success, .uncertain,
                       reads: [FieldState(value: nil, selection: nil, focused: true), field()])
    let sameText = FieldState(value: "a🎙b", selection: CFRange(location: 1, length: 2), focused: true)
    guard let sameReplacement = TextReplacement(field: sameText, text: "🎙"),
          !sameReplacement.isInserted(sameText), sameReplacement.isInserted(field("a🎙b", at: 3)) else {
        throw failure("Replacing identical text requires a changed selection")
    }
    guard isPasteEditor(role: kAXTextAreaRole, subrole: nil, enabled: nil, focused: nil),
          !isPasteEditor(role: kAXButtonRole, subrole: nil, enabled: true, focused: true),
          !isPasteEditor(role: kAXTextFieldRole, subrole: kAXSecureTextFieldSubrole, enabled: true, focused: true),
          !isPasteEditor(role: kAXTextAreaRole, subrole: nil, enabled: false, focused: true),
          !isPasteEditor(role: kAXTextAreaRole, subrole: nil, enabled: true, focused: false) else {
        throw failure("Unverified paste editor check failed")
    }
    guard let quoted = TextReplacement(field: field("", at: 0), text: "\"I'm trying.\""),
          quoted.isInserted(field("“I’m trying.”", at: 13)),
          !quoted.isInserted(field("“I’m trying!”", at: 13)),
          let equivalent = TextReplacement(
              field: FieldState(value: "I’m", selection: CFRange(location: 0, length: 3), focused: true),
              text: "I'm"),
          !equivalent.isInserted(FieldState(value: "I’m", selection: CFRange(location: 0, length: 3), focused: true)) else {
        throw failure("Smart-quote readback must match the rest of the text and observe an edit")
    }
    let noSelection = FieldState(value: "aa", selection: nil, focused: true)
    guard let added = TextReplacement(field: noSelection, text: "ax"),
          added.selection == nil,
          added.isInserted(FieldState(value: "aaxa", selection: nil, focused: false)),
          !added.isInserted(noSelection),
          !added.isInserted(FieldState(value: "xaaa", selection: nil, focused: true)),
          !added.isInserted(FieldState(value: "aax!", selection: nil, focused: true)),
          !added.isInserted(FieldState(value: "axa", selection: nil, focused: true)),
          !added.isInserted(FieldState(value: nil, selection: nil, focused: true)) else {
        throw failure("Readback without selection must show one whole addition to the original text")
    }
    guard let lines = TextReplacement(field: field("", at: 0), text: "one\ntwo"),
          lines.isInserted(field("one\r\ntwo\n", at: 9)),
          !lines.isInserted(field("one\ntwo\n\n", at: 9)),
          !lines.isInserted(field("one\ntwo!\n", at: 9)),
          let unchanged = TextReplacement(
              field: FieldState(value: "one\n", selection: CFRange(location: 0, length: 4), focused: true),
              text: "one"),
          !unchanged.isInserted(field("one\n", at: 3)) else {
        throw failure("A paragraph boundary may differ only after an observable edit")
    }
    guard isPasteEditor(role: kAXGroupRole, subrole: nil, enabled: true, focused: true, selectedTextWritable: true),
          !isPasteEditor(role: kAXGroupRole, subrole: nil, enabled: true, focused: true, selectedTextWritable: false),
          !isPasteEditor(role: kAXTextFieldRole, subrole: kAXSecureTextFieldSubrole, enabled: true, focused: true, selectedTextWritable: true) else {
        throw failure("Custom editor capability must not override the focus and secure-field checks")
    }
    // Shortcut dispatch with events that are built but never posted.
    let hotkeys = Hotkeys()
    hotkeys.bindings = [Binding(id: "f6", key: "f6", modifiers: [], enabled: true), Binding(id: "ctrl-escape", key: "escape", modifiers: ["ctrl"], enabled: true)]
    var sent: [String] = []
    func key(_ code: CGKeyCode, down: Bool, flags: CGEventFlags = []) throws {
        guard let event = CGEvent(keyboardEventSource: nil, virtualKey: code, keyDown: down) else { throw failure("Cannot build key event") }
        event.flags = flags
        _ = hotkeys.dispatch(down ? .keyDown : .keyUp, event, target: { [:] }, send: { sent.append("\($0["event"]!) \($0["binding"] ?? $0["reason"]!)") })
    }
    try key(97, down: true)
    try key(53, down: true, flags: .maskControl); try key(53, down: true, flags: .maskControl); try key(53, down: false)
    try key(97, down: false)
    guard sent == ["down f6", "cancel escape"] else { throw failure("escape binding during a hold: \(sent)") }
    sent = []; try key(97, down: true); try key(53, down: true); try key(97, down: false)
    guard sent == ["down f6", "cancel escape"] else { throw failure("plain escape during a hold: \(sent)") }
    guard let repeatKey = CGEvent(keyboardEventSource: nil, virtualKey: 97, keyDown: true) else { throw failure("Cannot create repeat") }
    repeatKey.flags = []
    repeatKey.setIntegerValueField(.keyboardEventAutorepeat, value: 1)
    let consumed = hotkeys.dispatch(.keyDown, repeatKey, target: { [:] }, send: { _ in sent.append("unexpected repeat") })
    guard !consumed && sent == ["down f6", "cancel escape"] else { throw failure("repeat restarted cancelled hold") }
    hotkeys.bindings = [Binding(id: "right", key: "right_ctrl", modifiers: [], enabled: true),
                        Binding(id: "fn", key: "fn", modifiers: [], enabled: true),
                        Binding(id: "number", key: "1", modifiers: ["ctrl"], enabled: true)]
    func flags(_ code: CGKeyCode, _ flags: CGEventFlags) throws {
        guard let event = CGEvent(keyboardEventSource: nil, virtualKey: code, keyDown: true) else { throw failure("Cannot create flags event") }
        event.type = .flagsChanged
        event.flags = flags
        _ = hotkeys.dispatch(.flagsChanged, event, target: { [:] }, send: {
            sent.append("\($0["event"]!) \($0["binding"]!)")
        })
    }
    sent = []
    try flags(59, .maskControl)
    try key(18, down: true, flags: .maskControl)
    try flags(59, [])
    try key(18, down: false)
    guard sent == ["down number", "up number"] else { throw failure("Left Control + 1") }
    sent = []
    try flags(62, [.maskControl, CGEventFlags(rawValue: 0x2000)])
    try flags(62, .maskControl)
    try flags(59, .maskControl)
    try flags(62, [.maskControl, CGEventFlags(rawValue: 1)])
    guard sent == ["down right", "up right"] else { throw failure("Right Control hold") }
    sent = []
    try key(126, down: true, flags: .maskSecondaryFn)
    try flags(63, .maskSecondaryFn)
    try flags(63, [])
    guard sent == ["down fn", "up fn"] else { throw failure("Fn hold") }
    for (code, name, mask) in [(54, "right_cmd", CGEventFlags.maskCommand), (60, "right_shift", .maskShift), (61, "right_alt", .maskAlternate)] {
        hotkeys.bindings = [Binding(id: name, key: name, modifiers: [], enabled: true)]
        sent = []
        try flags(CGKeyCode(code), mask)
        try flags(CGKeyCode(code), [])
        guard sent == ["down " + name, "up " + name] else { throw failure(name + " hold") }
    }
    let sample = clockSample()
    guard abs(continuous() - (sample.awake + sample.sleepOffset)) < 1 else { throw failure("sleep offset does not relate the two clocks") }
    return ["passed": true, "cases": 58]
}
@MainActor
func playSource(_ path: String, startMs: Int64) async throws {
    let player = try AVAudioPlayer(contentsOf: URL(fileURLWithPath: path))
    let start = Double(startMs) / 1000
    guard start >= 0, start < player.duration else { throw failure("Choose a position before the end of the audio") }
    player.currentTime = start
    guard player.play() else { throw failure("Couldn’t start audio playback") }
    while player.isPlaying {
        try await Task.sleep(nanoseconds: 75_000_000)
    }
}

// One source interval, scheduled by frame straight from the original file. The
// player node ends on the last requested frame; no copy of the audio is made.
let unreadableSourceStatus: Int32 = 3

func intervalFrames(_ file: AVAudioFile, startMs: Int64, durationMs: Int64) -> (first: AVAudioFramePosition, count: AVAudioFrameCount)? {
    let rate = file.processingFormat.sampleRate
    let first = AVAudioFramePosition((Double(startMs) * rate / 1000).rounded())
    let requested = AVAudioFramePosition((Double(startMs + durationMs) * rate / 1000).rounded())
    let last = min(requested, file.length)
    guard first >= 0, first < last, last - first <= AVAudioFramePosition(UInt32.max) else { return nil }
    return (first, AVAudioFrameCount(last - first))
}

func playInterval(_ path: String, startMs: Int64, durationMs: Int64) throws {
    guard startMs >= 0, durationMs > 0, durationMs <= 7_200_000 else { throw failure("Invalid playback interval") }
    // Sources AVFoundation cannot read, or cannot place on the mixer without a
    // channel layout, are reported before any sound so the caller can stream them.
    guard let file = try? AVAudioFile(forReading: URL(fileURLWithPath: path)),
          file.processingFormat.channelCount <= 2,
          let interval = intervalFrames(file, startMs: startMs, durationMs: durationMs)
    else { exit(unreadableSourceStatus) }
    let engine = AVAudioEngine()
    let player = AVAudioPlayerNode()
    engine.attach(player)
    engine.connect(player, to: engine.mainMixerNode, format: file.processingFormat)
    try engine.start()
    defer { player.stop(); engine.stop() }
    let finished = DispatchSemaphore(value: 0)
    player.scheduleSegment(file, startingFrame: interval.first, frameCount: interval.count, at: nil,
                           completionCallbackType: .dataPlayedBack) { _ in finished.signal() }
    player.play()
    let deadline = Date().addingTimeInterval(Double(interval.count) / file.processingFormat.sampleRate + 5)
    while finished.wait(timeout: .now() + 0.05) != .success {
        // A changed or removed output device stops the engine.
        guard engine.isRunning, Date() < deadline else { throw failure("Audio playback stalled") }
    }
}

// Renders the scheduling used above without an audio device, over a synthetic
// file whose samples are positive only inside the requested interval.
func playbackSelfTest(_ scratch: URL) throws -> [String: Any] {
    let rate = 16000.0
    guard let format = AVAudioFormat(standardFormatWithSampleRate: rate, channels: 1),
          let source = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: 16000),
          let rendered = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: 1024)
    else { throw failure("Could not build playback fixtures") }
    source.frameLength = 16000
    for frame in 0..<16000 { source.floatChannelData![0][frame] = (4000..<8000).contains(frame) ? 0.5 : -0.5 }
    let url = scratch.appendingPathComponent("interval.caf")
    // The pool closes the writer before the fixture is read back.
    try autoreleasepool { try AVAudioFile(forWriting: url, settings: format.settings).write(from: source) }
    let file = try AVAudioFile(forReading: url)
    guard let interval = intervalFrames(file, startMs: 250, durationMs: 250),
          let tail = intervalFrames(file, startMs: 900, durationMs: 500),
          intervalFrames(file, startMs: 1000, durationMs: 100) == nil
    else { throw failure("Interval bounds are wrong") }

    let engine = AVAudioEngine()
    let player = AVAudioPlayerNode()
    try engine.enableManualRenderingMode(.offline, format: format, maximumFrameCount: 1024)
    engine.attach(player)
    engine.connect(player, to: engine.mainMixerNode, format: format)
    try engine.start()
    defer { player.stop(); engine.stop() }
    player.scheduleSegment(file, startingFrame: interval.first, frameCount: interval.count, at: nil, completionHandler: nil)
    player.play()
    var inside = 0
    var outside = 0
    for _ in 0..<12 {
        guard try engine.renderOffline(1024, to: rendered) == .success else { throw failure("Offline rendering failed") }
        for frame in 0..<Int(rendered.frameLength) {
            let sample = rendered.floatChannelData![0][frame]
            if sample > 0.25 { inside += 1 }
            if sample < -0.25 { outside += 1 }
        }
    }
    return ["first_frame": interval.first, "frame_count": interval.count, "tail_frame_count": tail.count,
            "rendered_inside": inside, "rendered_outside": outside]
}

// A fixed queue of decoded mono PCM buffers. Progress comes from the audio
// device's played-back completions rather than bytes read from the producer.
private final class PCMPlaybackProgress: @unchecked Sendable {
    private let lock = NSLock()
    private var played: Int64 = 0

    func completed(_ frames: Int64) {
        lock.lock()
        defer { lock.unlock() }
        played += frames
        FileHandle.standardOutput.write(Data("\(played)\n".utf8))
    }
}

func playPCM() throws {
    let blockFrames = 2048
    let capacity = 4
    let slots = DispatchSemaphore(value: capacity)
    let progress = PCMPlaybackProgress()
    let engine = AVAudioEngine()
    let player = AVAudioPlayerNode()
    guard let format = AVAudioFormat(standardFormatWithSampleRate: 48000, channels: 1) else {
        throw failure("Could not configure playback")
    }
    engine.attach(player)
    engine.connect(player, to: engine.mainMixerNode, format: format)
    try engine.start()
    defer { player.stop(); engine.stop() }

    var queued = 0
    let bytesPerBlock = blockFrames * MemoryLayout<Float>.size
    while true {
        guard slots.wait(timeout: .now() + 15) == .success, engine.isRunning else {
            throw failure("Audio playback stalled")
        }
        var bytes = Data()
        while bytes.count < bytesPerBlock {
            guard let part = try FileHandle.standardInput.read(upToCount: bytesPerBlock - bytes.count),
                  !part.isEmpty else { break }
            bytes.append(part)
        }
        if bytes.isEmpty {
            slots.signal()
            break
        }
        guard bytes.count % MemoryLayout<Float>.size == 0,
              let buffer = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: AVAudioFrameCount(blockFrames)),
              let samples = buffer.floatChannelData?[0] else { throw failure("Invalid playback samples") }
        buffer.frameLength = AVAudioFrameCount(bytes.count / MemoryLayout<Float>.size)
        _ = bytes.copyBytes(to: UnsafeMutableRawBufferPointer(start: samples, count: bytes.count))
        let frames = Int64(buffer.frameLength)
        player.scheduleBuffer(buffer, completionCallbackType: .dataPlayedBack) { _ in
            progress.completed(frames)
            slots.signal()
        }
        queued += 1
        if queued == capacity { player.play() }
    }
    if queued > 0 && queued < capacity { player.play() }
    for _ in 0..<capacity {
        guard slots.wait(timeout: .now() + 15) == .success else {
            throw failure("Audio output did not finish")
        }
    }
}

@main struct Bridge {
    static func main() async {
        do {
            let parent=getppid();if parent==1{exit(1)};let watchdog=DispatchSource.makeTimerSource(queue:DispatchQueue.global());watchdog.schedule(deadline:.now()+1,repeating:1);watchdog.setEventHandler{if getppid() != parent{exit(1)}};watchdog.resume();defer{watchdog.cancel()}
            let args=CommandLine.arguments;guard args.count>=2 else{throw failure("Expected devices, permissions, target, insert, record, or hotkeys")}
            switch args[1]{
            case "play-pcm":
                try playPCM()
            case "play-source":
                guard args.count == 4, let startMs = Int64(args[3]) else { throw failure("Playback needs a file and a start time") }
                try await playSource(args[2], startMs: startMs)
            case "play-interval":
                guard args.count == 5, let startMs = Int64(args[3]), let durationMs = Int64(args[4]) else { throw failure("Interval playback needs a file, a start time and a duration") }
                try playInterval(args[2], startMs: startMs, durationMs: durationMs)
            case "playback-self-test":
                guard args.count == 3 else { throw failure("playback self-test requires an empty scratch directory") }
                emit(try playbackSelfTest(URL(fileURLWithPath: args[2])))
            case "clipboard-self-test":emit(try clipboardSelfTest())
            case "delivery-self-test":emit(try deliverySelfTest())
            case "capture-health-self-test":
                guard args.count == 3 else { throw failure("capture health self-test requires an empty scratch directory") }
                emit(try await captureHealthSelfTest(URL(fileURLWithPath: args[2])))
            case "capture-self-test":guard args.count==3 else{throw failure("capture self-test requires an empty scratch directory")};emit(try await captureSelfTest(URL(fileURLWithPath:args[2])))
            case "clipboard-test-child":guard args.count==4 else{throw failure("test child requires private pasteboard and directory")};try clipboardTestChild(board:args[2],directory:args[3])
            case "clipboard-recover":guard args.count==3 else{throw failure("clipboard recovery requires its own directory")};emit(try recoverClipboard(URL(fileURLWithPath:args[2])))
            case "devices":emit(["devices":try inputDevices()])
            case "permissions":emit(["microphone_status":AVCaptureDevice.authorizationStatus(for:.audio).rawValue,"screen_capture":CGPreflightScreenCaptureAccess(),"accessibility":AXIsProcessTrusted(),"input_monitoring":CGPreflightListenEventAccess(),"prompts_requested":false])
            case "target":emit(try target(bundle:args.count==3 ? args[2]:nil))
            case "insert":guard args.count==3 else{throw failure("insert requires a JSON file")};let o=try JSONSerialization.jsonObject(with:Data(contentsOf:URL(fileURLWithPath:args[2]))) as! [String:Any];emit(try insert(o))
            case "record":guard args.count==3 else{throw failure("record requires a JSON file")};let o=try JSONSerialization.jsonObject(with:Data(contentsOf:URL(fileURLWithPath:args[2]))) as! [String:Any];emit(["event":"completed","report":try await record(o)])
            case "hotkeys-silent":
                guard args.count == 4 else { throw failure("Silent hotkeys require bindings and the selected microphone") }
                try Hotkeys().run(path: args[2], silentMicrophone: args[3])
            case "hotkeys":guard args.count==3 else{throw failure("hotkeys requires a bindings file")};try Hotkeys().run(path:args[2])
            default:throw failure("Unknown bridge command")
            }
        }catch{emit(["event":"failed","message":error.localizedDescription]);exit(1)}
    }
}
