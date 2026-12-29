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
func failure(_ message: String) -> NSError { NSError(domain: "ParakeetLocal", code: 1, userInfo: [NSLocalizedDescriptionKey: message]) }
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
func fieldState(_ values: [AnyObject]) -> FieldState {
    guard values.count == 3 else { return FieldState(value: nil, selection: nil, focused: nil) }
    let value = values[0] as? String
    var range = CFRange(); var selection: CFRange?
    if CFGetTypeID(values[1]) == AXValueGetTypeID(), AXValueGetValue(values[1] as! AXValue, .cfRange, &range) { selection = range }
    // An empty field may not report a selection.
    else if value?.isEmpty == true { selection = CFRange(location: 0, length: 0) }
    return FieldState(value: value, selection: selection, focused: CFGetTypeID(values[2]) == CFBooleanGetTypeID() ? (values[2] as! Bool) : nil)
}
// Some custom editors expose text ranges but omit AXValue. Require an actual
// string reply even for a zero-length range. Missing data never means empty.
func verifiedRangeText(_ result: AnyObject?, length: Int) -> String? {
    guard let text = result as? String, text.utf16.count == length else { return nil }
    return text
}
func fieldText(_ element: AXUIElement) -> String? {
    func attribute(_ name: String) -> AnyObject? {
        var result: CFTypeRef?
        guard AXUIElementCopyAttributeValue(element, name as CFString, &result) == .success else { return nil }
        return result
    }
    if let text = attribute(kAXValueAttribute) as? String { return text }
    guard let count = attribute(kAXNumberOfCharactersAttribute) as? NSNumber,
          let length = Int(exactly: count), (0...1_000_000).contains(length) else { return nil }
    var range = CFRange(location: 0, length: length)
    var result: CFTypeRef?
    guard let axRange = AXValueCreate(.cfRange, &range),
          AXUIElementCopyParameterizedAttributeValue(element, kAXStringForRangeParameterizedAttribute as CFString, axRange, &result) == .success else { return nil }
    return verifiedRangeText(result, length: length)
}
func readFieldState(_ element: AXUIElement) -> FieldState {
    var values: CFArray?
    let attributes = [kAXValueAttribute, kAXSelectedTextRangeAttribute, kAXFocusedAttribute]
    let status = AXUIElementCopyMultipleAttributeValues(element, attributes as CFArray, AXCopyMultipleAttributeOptions(), &values)
    var reply = (values as? [AnyObject]) ?? []
    if status != .success || reply.count != 3 {
        reply = attributes.map { name in
            var result: CFTypeRef?
            guard AXUIElementCopyAttributeValue(element, name as CFString, &result) == .success, let result else { return kCFNull }
            return result
        }
    }
    if !(reply[0] is String), let text = fieldText(element) { reply[0] = text as NSString }
    return fieldState(reply)
}
// The last check before paste events. The app and the element cannot be read in one request, so
// they are read in turn: field, app, field, app. The second field read sees a change during the
// first app lookup. A wrong app is the worse harm, so the app and then the system answer last.
// The last field read and both answers must return promptly, or the field is too old to use. A
// selection change in the same app during that last lookup goes unseen.
let maximumFinalCheck = 0.1
func checkPaste(expiresAt: Double?, token: String, value: String, selection: CFRange, app: () throws -> TargetState, field: () -> FieldState, foreground: () -> Bool, now: () -> Double) throws {
    func checkField() throws {
        let current = field()
        guard current.focused != false else { throw failure("Original focused element changed; recognized text was retained") }
        guard current.value == value else { throw failure("Original target changed before paste; text retained") }
        guard let found = current.selection, found.location == selection.location, found.length == selection.length else { throw failure("Original selection changed or became unreadable before paste; text retained") }
    }
    try checkField()
    _ = try app()
    let asked = now()
    try checkField()
    try checkDelivery(expiresAt: expiresAt, token: token, state: app, foreground: {
        let inFront = foreground()
        guard now() - asked <= maximumFinalCheck else { throw failure("Original app was too slow to verify before paste; text retained") }
        return inFront
    }, now: now)
}
func stringProperty(_ device: AudioDeviceID, _ selector: AudioObjectPropertySelector) -> String {
    var address = AudioObjectPropertyAddress(mSelector: selector, mScope: kAudioObjectPropertyScopeGlobal, mElement: kAudioObjectPropertyElementMain)
    var result: CFString = "" as CFString; var size = UInt32(MemoryLayout<CFString>.size)
    guard AudioObjectGetPropertyData(device, &address, 0, nil, &size, &result) == noErr else { return "" }
    return result as String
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
    if AXUIElementSetAttributeValue(element, kAXSelectedTextAttribute as CFString, text as CFString) == .success { return ["inserted":true,"method":"accessibility","verification":"accessibility_acknowledged"] }
    guard let directory=options["clipboard_recovery_directory"] as? String else {throw failure("Target does not support direct insertion; clipboard recovery is not configured. Text retained")}
    return try clipboardInsert(element:element,pid:pid,token:token,expiresAt:expiresAt,text:text,directory:URL(fileURLWithPath:directory))
}

final class TrackWriter {
    let source: String; let path: URL; let origin: Double
    private let queue: DispatchQueue; private let lock = NSLock(); private var pending = 0
    private var healthyFrames: Int64 = 0; private var lastCallback: Double = 0; private var latestPeak:Float = 0; private var healthRate:Double = 0
    private var file: AVAudioFile?; private var first: Double?; private var anchored = false; private var undatedAudio = false; private var rate: Double = 0
    private var written: Int64 = 0; private var timeline: Int64 = 0; private var dropped = 0; private var gaps: [[String: Any]] = []; private var errors: [String] = []; private var failed=false; private var peak: Float = 0
    // Dictation only. `spans` and `cutoff` are guarded by `lock`; `placed` and `format` belong to `queue`.
    private let dictation: Bool; private var spans: [(start: Double, end: Double)] = []; private var cutoff: Double?
    private var placed: [(position: Int64, frames: Int64, start: Double?)] = []; private var format: AVAudioFormat?
    init(source: String, directory: URL, origin: Double, dictation: Bool = false) { self.source = source; self.path = directory.appendingPathComponent(source + "-raw.caf"); self.origin = origin; self.dictation = dictation; self.queue = DispatchQueue(label: "parakeet.writer." + source) }
    // A nil host time means the buffer carried none: it proves no coverage. A dictation appends it in order and
    // never discards it, because arrival time cannot tell whether it was captured before the release.
    func enqueue(_ buffer: AVAudioPCMBuffer, hostSeconds captured: Double?) {
        // An empty buffer holds no audio, so it must not count toward dictation coverage.
        if dictation && buffer.frameLength == 0 { return }
        let hostSeconds = captured ?? monotonic()
        lock.lock()
        if let cutoff = cutoff, let start = captured, start >= cutoff { spans.append((start, start)); lock.unlock(); return }
        if dictation, let start = captured { spans.append((start, start + Double(buffer.frameLength) / buffer.format.sampleRate)) }
        if pending >= 32 { dropped += 1; lock.unlock(); return }; pending += 1; lock.unlock()
        queue.async { [self] in
            defer { lock.lock(); pending -= 1; lock.unlock() }
            do {
                if failed{return}
                if file == nil { file = try AVAudioFile(forWriting: path, settings: buffer.format.settings, commonFormat: buffer.format.commonFormat, interleaved: buffer.format.isInterleaved); rate = buffer.format.sampleRate; first = hostSeconds; emit(["event": "first_buffer", "source": source, "start_offset_ms": dictation && captured == nil ? NSNull() : max(0, Int((hostSeconds-origin)*1000)) as Any, "sample_rate": rate]) }
                // Untimed buffers that came first leave the timeline unanchored until a timed one arrives.
                if dictation && !anchored && captured != nil { first = hostSeconds - Double(timeline) / rate; anchored = true }
                guard let first = first, let file = file else { return }
                guard buffer.format.sampleRate==rate && buffer.format.channelCount==file.processingFormat.channelCount else{throw failure("Source audio format changed during capture; retained original format audio")}
                let expected = Int64(max(0, (hostSeconds-first)*rate))
                let delta = dictation && captured == nil ? 0 : expected - timeline
                if delta > Int64(rate * 0.1) {
                    guard delta < Int64(rate*7200) else { throw failure("Implausible source timestamp jump") }
                    gaps.append(["startFrame": timeline, "frames": delta, "reason": "capture_timestamp_gap"])
                    var missing = delta
                    while missing > 0 { let count = AVAudioFrameCount(min(missing, 4096)); guard let silence = AVAudioPCMBuffer(pcmFormat: buffer.format, frameCapacity: count) else { throw failure("Cannot allocate gap buffer") }; silence.frameLength = count; for audio in UnsafeMutableAudioBufferListPointer(silence.mutableAudioBufferList) { if let data = audio.mData { memset(data, 0, Int(audio.mDataByteSize)) } }; try file.write(from: silence); missing -= Int64(count) }
                    timeline += delta
                }
                // Undated audio takes up an unknown stretch of the timeline, so a later timestamp cannot be called out of order.
                if delta < -Int64(rate * 0.1) && !undatedAudio { errors.append("Out-of-order native audio buffer rejected"); return }
                var bufferPeak:Float=0
                let count=Int(buffer.frameLength);let channels=Int(buffer.format.channelCount)
                for channel in 0..<channels { for frame in 0..<count {
                    let bank=buffer.format.isInterleaved ? 0:channel;let index=buffer.format.isInterleaved ? frame*channels+channel:frame
                    let sample:Float
                    if let data=buffer.floatChannelData {sample=data[bank][index]}else if let data=buffer.int16ChannelData {sample=Float(data[bank][index])/32768}else if let data=buffer.int32ChannelData {sample=Float(data[bank][index])/2147483648}else{sample=0}
                    if sample.isFinite{bufferPeak=max(bufferPeak,abs(sample))}
                }}
                peak=max(peak,bufferPeak)
                if dictation { format = buffer.format; undatedAudio = undatedAudio || captured == nil }
                try file.write(from: buffer)
                if dictation { placed.append((timeline, Int64(buffer.frameLength), captured)) }
                written += Int64(buffer.frameLength); timeline += Int64(buffer.frameLength); lock.lock(); healthyFrames=written; lastCallback=monotonic();latestPeak=bufferPeak;healthRate=rate; lock.unlock()
            } catch { failed=true;errors.append(error.localizedDescription);emit(["event":"source_failed","source":source,"message":error.localizedDescription]) }
        }
    }
    // With `keepWriting`, audio that arrives later is still saved on the failed track.
    func markFailure(_ reason:String,keepWriting:Bool=false){queue.async{[self] in if !keepWriting{failed=true};errors.append(reason);emit(["event":"source_failed","source":source,"message":reason])}}
    func health() -> [String: Any] { lock.lock(); defer { lock.unlock() }; return ["peak_amplitude":latestPeak,"sample_rate":healthRate,"written_frames": healthyFrames, "seconds_since_buffer": lastCallback > 0 ? monotonic()-lastCallback : NSNull(), "first_buffer_ready": healthyFrames > 0, "is_receiving": healthyFrames > 0 && monotonic()-lastCallback < 3] }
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
            if let start = buffer.start { frames = min(buffer.frames, Int64(max(0, (end - start) * rate))) } else { frames = buffer.frames }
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
        let short = try queue.sync {
            file = nil
            guard dictation && first != nil else { return false }
            let savedLength = try AVAudioFile(forReading: path).length
            let short = savedLength < timeline
            try trim(savedLength: savedLength)
            if short { errors.append("Saved audio is shorter than captured audio") }
            return short
        }
        lock.lock(); let stalled=healthyFrames>0 && monotonic()-lastCallback>3; lock.unlock(); if stalled{errors.append("Source stalled before finalization")}
        lock.lock(); let drops = dropped; let lastWrite = lastCallback; let release = cutoff; lock.unlock()
        // Undated or missing audio moves later samples by an unknown amount, so the track cannot be placed in the recording.
        var result: [String: Any] = ["startOffsetMs": (undatedAudio || short ? nil : first).map { max(0, Int(($0-origin)*1000)) } as Any? ?? NSNull(), "sampleRate": rate, "writtenFrameCount": written, "timelineFrameCount": timeline, "droppedBuffers": drops, "gaps": gaps, "errors": errors, "peakAmplitude": peak, "firstBufferReceived": first != nil]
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
    let writer: TrackWriter; var errors: [String] = []
    init(_ writer: TrackWriter) { self.writer = writer }
    func stream(_ stream: SCStream, didOutputSampleBuffer sample: CMSampleBuffer, of type: SCStreamOutputType) {
        guard type == .audio, CMSampleBufferDataIsReady(sample), let description = CMSampleBufferGetFormatDescription(sample), let asbd = CMAudioFormatDescriptionGetStreamBasicDescription(description), let format = AVAudioFormat(streamDescription: asbd), let pcm = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: AVAudioFrameCount(CMSampleBufferGetNumSamples(sample))) else { return }
        pcm.frameLength = pcm.frameCapacity
        guard CMSampleBufferCopyPCMDataIntoAudioBufferList(sample, at: 0, frameCount: Int32(pcm.frameLength), into: pcm.mutableAudioBufferList) == noErr else { return }
        let timestamp = CMSampleBufferGetPresentationTimeStamp(sample).seconds
        writer.enqueue(pcm, hostSeconds: timestamp.isFinite ? timestamp : monotonic())
    }
    func stream(_ stream: SCStream, didStopWithError error: Error) { errors.append(error.localizedDescription); emit(["event":"source_failed","source":"system","message":error.localizedDescription]) }
}
final class StopFlag {
    private let lock = NSLock(); private var time: Double?
    // The first stop wins. `at` is the key release time when the caller has one.
    func stop(at: Double? = nil) { lock.lock(); if time == nil { time = at ?? monotonic() }; lock.unlock() }
    func requested() -> Double? { lock.lock(); defer {lock.unlock()};return time }
}
// Keeps a dictation's tap running until its audio reaches the cutoff, for at most a second.
// Meetings have no cutoff and finish at once.
func finishCapture(_ writer: TrackWriter, cutoff: Double?) async throws {
    guard let cutoff = cutoff else { return }
    let deadline = monotonic() + 1
    while !writer.reached(cutoff) && monotonic() < deadline { try await Task.sleep(nanoseconds: 10_000_000) }
    writer.cut(at: cutoff)
}
final class CaptureSessionMicrophone: NSObject, AVCaptureAudioDataOutputSampleBufferDelegate {
    let writer: TrackWriter
    let session = AVCaptureSession()
    let device: AVCaptureDevice
    private let output = AVCaptureAudioDataOutput()
    private var runtimeFailure: NSObjectProtocol?

    init(uid: String, writer: TrackWriter) throws {
        guard let device = AVCaptureDevice(uniqueID: uid), device.isConnected,
              device.hasMediaType(.audio) else {
            throw failure("The selected microphone is unavailable to the audio capture session")
        }
        self.device = device
        self.writer = writer
        super.init()
        let input = try AVCaptureDeviceInput(device: device)
        guard session.canAddInput(input), session.canAddOutput(output) else {
            throw failure("Unable to configure the selected microphone")
        }
        session.addInput(input)
        session.addOutput(output)
        output.setSampleBufferDelegate(self, queue: DispatchQueue(label: "parakeet.microphone.session"))
        runtimeFailure = NotificationCenter.default.addObserver(
            forName: AVCaptureSession.runtimeErrorNotification, object: session, queue: nil
        ) { [weak self] notification in
            let error = notification.userInfo?[AVCaptureSessionErrorKey] as? NSError
            self?.writer.markFailure(error?.localizedDescription ?? "Microphone capture session failed")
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

    func captureOutput(_ output: AVCaptureOutput, didOutput sample: CMSampleBuffer, from connection: AVCaptureConnection) {
        guard CMSampleBufferDataIsReady(sample),
              let description = CMSampleBufferGetFormatDescription(sample),
              let asbd = CMAudioFormatDescriptionGetStreamBasicDescription(description),
              let format = AVAudioFormat(streamDescription: asbd),
              let pcm = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: AVAudioFrameCount(CMSampleBufferGetNumSamples(sample))) else { return }
        pcm.frameLength = pcm.frameCapacity
        guard CMSampleBufferCopyPCMDataIntoAudioBufferList(sample, at: 0, frameCount: Int32(pcm.frameLength), into: pcm.mutableAudioBufferList) == noErr else { return }
        let timestamp = session.synchronizationClock.map {
            CMSyncConvertTime(sample.presentationTimeStamp, from: $0, to: CMClockGetHostTimeClock()).seconds
        }.flatMap { $0.isFinite ? $0 : nil }
        writer.enqueue(pcm, hostSeconds: timestamp)
    }
}

enum LiveMicrophone {
    case engine(AVAudioEngine)
    case captureSession(CaptureSessionMicrophone)

    func currentUID() -> String? {
        switch self {
        case .engine(let engine):
            guard let unit = engine.inputNode.audioUnit else { return nil }
            var device = AudioDeviceID(0)
            var size = UInt32(MemoryLayout<AudioDeviceID>.size)
            let status = AudioUnitGetProperty(unit, kAudioOutputUnitProperty_CurrentDevice,
                kAudioUnitScope_Global, 0, &device, &size)
            return status == noErr ? stringProperty(device, kAudioDevicePropertyDeviceUID) : nil
        case .captureSession(let microphone):
            return microphone.session.isRunning && microphone.device.isConnected
                ? microphone.device.uniqueID : nil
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

func startMicrophone(_ uid:String?,_ mic:TrackWriter) async -> (LiveMicrophone?,String?,String?) {
    if let uid=uid {
        do {
            let devices=try inputDevices();guard let device=devices.first(where: { ($0["uid"] as? String)==uid }), var deviceID=device["device_id"] as? AudioDeviceID else { throw failure("Selected microphone is unavailable; no silent default fallback") }
            let permission=await AVCaptureDevice.requestAccess(for:.audio);guard permission else { throw failure("Microphone permission denied") }
            let e=AVAudioEngine();let node=e.inputNode;guard let unit=node.audioUnit else {throw failure("Microphone AudioUnit unavailable")}
            let status=AudioUnitSetProperty(unit,kAudioOutputUnitProperty_CurrentDevice,kAudioUnitScope_Global,0,&deviceID,UInt32(MemoryLayout<AudioDeviceID>.size));guard status==noErr else{throw failure("Cannot select microphone: OSStatus \(status)")}
            var actual=AudioDeviceID(0);var size=UInt32(MemoryLayout<AudioDeviceID>.size);guard AudioUnitGetProperty(unit,kAudioOutputUnitProperty_CurrentDevice,kAudioUnitScope_Global,0,&actual,&size)==noErr, actual==deviceID else{throw failure("Effective microphone differs from selected input")};let effectiveUID=stringProperty(actual,kAudioDevicePropertyDeviceUID)
            node.installTap(onBus:0,bufferSize:4096,format:nil){buffer,time in if let copy=copyBuffer(buffer){mic.enqueue(copy,hostSeconds:time.isHostTimeValid ? AVAudioTime.seconds(forHostTime:time.hostTime):nil)} }
            e.prepare()
            do {
                try e.start()
                return (.engine(e), effectiveUID, nil)
            } catch let error as NSError {
                e.stop()
                node.removeTap(onBus: 0)
                guard error.code == Int(kAudioUnitErr_FormatNotSupported),
                      mic.health()["first_buffer_ready"] as? Bool != true else { throw error }
                let retry = try CaptureSessionMicrophone(uid: uid, writer: mic)
                try retry.start()
                emit(["event": "microphone_format_recovered", "source": "microphone"])
                return (.captureSession(retry), uid, nil)
            }
        }catch{emit(["event":"source_failed","source":"microphone","message":error.localizedDescription]);return (nil,nil,"microphone: "+error.localizedDescription)}
    }
    return (nil,nil,nil)
}
func startSystemAudio(_ enabled:Bool,_ system:TrackWriter) async -> (SCStream?,SystemOutput?,String?) {
    if enabled {
        do {
            let content=try await SCShareableContent.excludingDesktopWindows(false,onScreenWindowsOnly:true);guard let display=content.displays.first else{throw failure("No display available for system audio capture")}
            let filter=SCContentFilter(display:display,excludingWindows:[]);let config=SCStreamConfiguration();config.width=2;config.height=2;config.minimumFrameInterval=CMTime(value:1,timescale:1);config.showsCursor=false;config.capturesAudio=true;config.excludesCurrentProcessAudio=true;config.sampleRate=48000;config.channelCount=2
            let output=SystemOutput(system);let capture=SCStream(filter:filter,configuration:config,delegate:output);try capture.addStreamOutput(output,type:.audio,sampleHandlerQueue:DispatchQueue(label:"parakeet.system"));try await capture.startCapture();return (capture,output,nil)
        } catch {
            let denied = (error as NSError).code == SCStreamError.Code.userDeclined.rawValue
            let message = denied ? "macOS declined system audio capture for this app" : error.localizedDescription
            emit(["event":"source_failed", "source":"system", "code":denied ? "permission_denied" : "startup_failed", "message":message])
            return (nil,nil,"system: "+message)
        }
    }
    return (nil,nil,nil)
}

func record(_ o: [String: Any]) async throws -> [String: Any] {
    guard let folder = o["directory"] as? String, let sessionID = o["id"] as? String else { throw failure("Missing recording directory or ID") }
    let directory = URL(fileURLWithPath: folder);try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
    let dictation=o["dictation"] as? Bool ?? false
    let origin=monotonic();let mic=TrackWriter(source:"microphone",directory:directory,origin:origin,dictation:dictation);let system=TrackWriter(source:"system",directory:directory,origin:origin)
    let stop=StopFlag();DispatchQueue.global().async { while let line=readLine() { let words=line.split(separator:" "); if words.first == "stop" { stop.stop(at:words.count>1 ? Double(words[1]):nil);return } };stop.stop() }
    var engine: LiveMicrophone?;var stream: SCStream?;var systemOutput: SystemOutput?;var startupErrors:[String]=[];var effectiveUID:String?;let requestedUID=o["microphone_uid"] as? String
    async let microphoneStart=startMicrophone(requestedUID,mic)
    async let systemStart=startSystemAudio(o["system_audio"] as? Bool ?? false,system)
    let (microphoneResult,systemResult)=await (microphoneStart,systemStart)
    engine=microphoneResult.0;effectiveUID=microphoneResult.1;stream=systemResult.0;systemOutput=systemResult.1
    if let error=microphoneResult.2{startupErrors.append(error)};if let error=systemResult.2{startupErrors.append(error)}
    guard engine != nil || stream != nil else{throw failure("No capture source started: "+startupErrors.joined(separator:"; "))}
    emit(["event":"capture_started","requested_microphone_uid":requestedUID as Any? ?? NSNull(),"effective_microphone_uid":effectiveUID as Any? ?? NSNull()])
    let maximum=(o["maximum_seconds"] as? Double) ?? 7200
    var lastHealth=0.0
    func checkDevice(_ elapsed: Double) {
        guard let active = engine, let requested = requestedUID else { return }
        let uid = active.currentUID()
        if uid != requested {
            active.stop()
            engine = nil
            effectiveUID = uid
            mic.markFailure("Selected microphone disconnected or effective device changed; no fallback accepted")
            startupErrors.append("Microphone device change at \(elapsed) seconds")
            emit(["event":"source_failed","source":"microphone","message":"Requested and effective input differ"])
            if stream == nil { stop.stop() }
        }
    }
    while stop.requested() == nil && monotonic()-origin<maximum {
        let elapsed=monotonic()-origin
        if elapsed-lastHealth>=1 {
            checkDevice(elapsed)
            let mh=mic.health();let sh=system.health();emit(["event":"health","elapsed_seconds":elapsed,"microphone":mh,"system":sh]);lastHealth=elapsed
            if elapsed>=12 && mh["first_buffer_ready"] as? Bool != true && sh["first_buffer_ready"] as? Bool != true {startupErrors.append("No source delivered usable buffers within 12 seconds");break}
        }
        // Detect the stop command promptly. finishCapture still waits for the
        // microphone buffers covering the actual key release.
        try await Task.sleep(nanoseconds: dictation ? 15_000_000 : 100_000_000)
    }
    if dictation { try await finishCapture(mic,cutoff:stop.requested() ?? monotonic()); checkDevice(monotonic()-origin) }
    engine?.stop();if let stream=stream{do{try await stream.stopCapture()}catch{startupErrors.append(error.localizedDescription)}}
    let micReport=try mic.report();let sysReport=try system.report();let duration=Int((monotonic()-origin)*1000)
    let report:[String:Any]=["id":sessionID,"sourceAlignment":["microphone":micReport,"system":sysReport],"elapsedDurationMs":duration,"requestedSystemAudio": o["system_audio"] as? Bool ?? false,"requestedMicrophoneUID":requestedUID as Any? ?? NSNull(),"effectiveMicrophoneUID":effectiveUID as Any? ?? NSNull(),"errors":startupErrors+(systemOutput?.errors ?? [])]
    let data=try JSONSerialization.data(withJSONObject:report,options:[.prettyPrinted,.sortedKeys]);try data.write(to:directory.appendingPathComponent("meeting-recording-metadata.json"),options:.atomic)
    let title=(o["title"] as? String) ?? "Meeting";let manifest:[String:Any]=["schema":"com.parakeet.local.capture","schemaVersion":1,"meeting":["id":sessionID,"title":title,"createdAt":o["created_at"] as? String ?? ISO8601DateFormatter().string(from:Date()),"durationMs":duration]]
    try JSONSerialization.data(withJSONObject:manifest,options:[.prettyPrinted,.sortedKeys]).write(to:directory.appendingPathComponent("manifest.json"),options:.atomic)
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
    func run(path:String) throws {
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
                let name = Bundle.main.object(forInfoDictionaryKey: "CFBundleName") as? String ?? "Parakeet Local"
                throw failure("Enable " + name + " under Privacy & Security → " + missing.joined(separator: " and ") + ". Reopen the app and retry.")
            }
            throw failure("macOS could not start the shortcut listener. Check for another app using the same shortcuts and retry.")
        }
        let source=CFMachPortCreateRunLoopSource(kCFAllocatorDefault,port,0);CFRunLoopAddSource(CFRunLoopGetCurrent(),source,.commonModes);CGEvent.tapEnable(tap:port,enable:true);emit(["event":"hotkeys_ready","active":bindings.count]);CFRunLoopRun()
    }
}
// Feeds synthetic buffers to the dictation finishing code. Opens no device and asks for no permission.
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
    let k = try await straddle("short-trim"); _ = k.health(); try await Task.sleep(nanoseconds: 200_000_000)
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
    func paste(_ name: String, refused: Bool, start: Double = release + 2, duringApp: (inout Target) -> Void = { _ in }, duringField: (Int, inout Target) -> Void = { _, _ in }, duringForeground: (inout Target) -> Void = { _ in }) throws {
        var target = Target(); target.clock = start
        var allowed = true
        do {
            try checkPaste(expiresAt: expiry, token: "field", value: "abcd", selection: CFRange(location: 1, length: 0), app: { target.appReads += 1; duringApp(&target); return TargetState(frontmost: target.frontmost, token: "field") }, field: { target.fieldReads += 1; duringField(target.fieldReads, &target); return target.field }, foreground: { duringForeground(&target); return target.foreground }, now: { target.clock })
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
    return ["passed": true, "cases": 43]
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

@main struct Bridge {
    static func main() async {
        do {
            let parent=getppid();if parent==1{exit(1)};let watchdog=DispatchSource.makeTimerSource(queue:DispatchQueue.global());watchdog.schedule(deadline:.now()+1,repeating:1);watchdog.setEventHandler{if getppid() != parent{exit(1)}};watchdog.resume();defer{watchdog.cancel()}
            let args=CommandLine.arguments;guard args.count>=2 else{throw failure("Expected devices, permissions, target, insert, record, or hotkeys")}
            switch args[1]{
            case "play-source":
                guard args.count == 4, let startMs = Int64(args[3]) else { throw failure("Playback needs a file and a start time") }
                try await playSource(args[2], startMs: startMs)
            case "clipboard-self-test":emit(try clipboardSelfTest())
            case "delivery-self-test":emit(try deliverySelfTest())
            case "capture-self-test":guard args.count==3 else{throw failure("capture self-test requires an empty scratch directory")};emit(try await captureSelfTest(URL(fileURLWithPath:args[2])))
            case "clipboard-test-child":guard args.count==4 else{throw failure("test child requires private pasteboard and directory")};try clipboardTestChild(board:args[2],directory:args[3])
            case "clipboard-recover":guard args.count==3 else{throw failure("clipboard recovery requires its own directory")};emit(try recoverClipboard(URL(fileURLWithPath:args[2])))
            case "devices":emit(["devices":try inputDevices()])
            case "permissions":emit(["microphone_status":AVCaptureDevice.authorizationStatus(for:.audio).rawValue,"screen_capture":CGPreflightScreenCaptureAccess(),"accessibility":AXIsProcessTrusted(),"input_monitoring":CGPreflightListenEventAccess(),"prompts_requested":false])
            case "target":emit(try target(bundle:args.count==3 ? args[2]:nil))
            case "insert":guard args.count==3 else{throw failure("insert requires a JSON file")};let o=try JSONSerialization.jsonObject(with:Data(contentsOf:URL(fileURLWithPath:args[2]))) as! [String:Any];emit(try insert(o))
            case "record":guard args.count==3 else{throw failure("record requires a JSON file")};let o=try JSONSerialization.jsonObject(with:Data(contentsOf:URL(fileURLWithPath:args[2]))) as! [String:Any];emit(["event":"completed","report":try await record(o)])
            case "hotkeys":guard args.count==3 else{throw failure("hotkeys requires a bindings file")};try Hotkeys().run(path:args[2])
            default:throw failure("Unknown bridge command")
            }
        }catch{emit(["event":"failed","message":error.localizedDescription]);exit(1)}
    }
}
