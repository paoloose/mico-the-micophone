// probe props            : Mico Mic's running state and consumer count
// probe tone <uid> <sec> : plays a 440 Hz tone into a device
import AudioToolbox
import CoreAudio
import Foundation

func addr(_ s: AudioObjectPropertySelector) -> AudioObjectPropertyAddress {
    AudioObjectPropertyAddress(mSelector: s, mScope: kAudioObjectPropertyScopeGlobal, mElement: kAudioObjectPropertyElementMain)
}
func device(_ uid: String) -> AudioDeviceID {
    var a = addr(kAudioHardwarePropertyTranslateUIDToDevice)
    var cf: CFString = uid as CFString
    var id = AudioDeviceID(0); var size = UInt32(4)
    let st = AudioObjectGetPropertyData(AudioObjectID(kAudioObjectSystemObject), &a, UInt32(MemoryLayout<CFString>.size), &cf, &size, &id)
    if st != 0 { print("translate failed \(st)") }
    return id
}
func fourcc(_ s: String) -> UInt32 { s.utf8.reduce(0) { $0 << 8 | UInt32($1) } }
let args = CommandLine.arguments
if args[1] == "props" {
    let id = device("mico.virtual-mic")
    var a = addr(kAudioDevicePropertyDeviceIsRunningSomewhere); var v = UInt32(0); var size = UInt32(4)
    print("id", id, "runningSomewhere st", AudioObjectGetPropertyData(id, &a, 0, nil, &size, &v), v)
    a = addr(fourcc("mcon")); var n: Unmanaged<CFNumber>?; size = 8
    let st = AudioObjectGetPropertyData(id, &a, 0, nil, &size, &n)
    print("mcon st", st, n.map { $0.takeRetainedValue() } as Any)
    a = addr(fourcc("mown")); size = 8
    print("mown st", AudioObjectGetPropertyData(id, &a, 0, nil, &size, &n), n.map { $0.takeRetainedValue() } as Any)
    exit(0)
}
var fmt = AudioStreamBasicDescription(mSampleRate: 48000, mFormatID: kAudioFormatLinearPCM,
    mFormatFlags: kAudioFormatFlagIsFloat | kAudioFormatFlagIsPacked, mBytesPerPacket: 8,
    mFramesPerPacket: 1, mBytesPerFrame: 8, mChannelsPerFrame: 2, mBitsPerChannel: 32, mReserved: 0)
var phase: Float = 0
let cb: AudioQueueOutputCallback = { _, q, buf in
    let n = Int(buf.pointee.mAudioDataBytesCapacity) / 8
    let p = buf.pointee.mAudioData.bindMemory(to: Float.self, capacity: n * 2)
    for i in 0..<n { let v = 0.3 * sin(phase); p[2*i] = v; p[2*i+1] = v; phase += 2 * .pi * 440 / 48000 }
    buf.pointee.mAudioDataByteSize = UInt32(n * 8)
    AudioQueueEnqueueBuffer(q, buf, 0, nil)
}
var queue: AudioQueueRef?
var st = AudioQueueNewOutput(&fmt, cb, nil, nil, nil, 0, &queue)
let q = queue!
var cfuid: CFString = args[2] as CFString
st = AudioQueueSetProperty(q, kAudioQueueProperty_CurrentDevice, &cfuid, UInt32(MemoryLayout<CFString>.size))
if st != 0 { print("set device failed \(st)"); exit(1) }
for _ in 0..<3 { var b: AudioQueueBufferRef?; AudioQueueAllocateBuffer(q, 4800 * 8, &b); cb(nil, q, b!) }
print("start", AudioQueueStart(q, nil))
CFRunLoopRunInMode(.defaultMode, Double(args[3])!, false)
AudioQueueStop(q, true)
