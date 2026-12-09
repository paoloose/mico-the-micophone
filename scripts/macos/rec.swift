// Records a device (by UID) for N seconds and prints peak/RMS per 100 ms; optional raw f32 dump.
import AudioToolbox
import Foundation

let args = CommandLine.arguments
let uid = args.count > 1 ? args[1] : "mico.virtual-mic"
let seconds = args.count > 2 ? Double(args[2])! : 3
let dump = args.count > 3 ? args[3] : nil

var fmt = AudioStreamBasicDescription(mSampleRate: 48000, mFormatID: kAudioFormatLinearPCM,
    mFormatFlags: kAudioFormatFlagIsFloat | kAudioFormatFlagIsPacked, mBytesPerPacket: 8,
    mFramesPerPacket: 1, mBytesPerFrame: 8, mChannelsPerFrame: 2, mBitsPerChannel: 32, mReserved: 0)
var all = [Float]()
let lock = NSLock()
var queue: AudioQueueRef?
let cb: AudioQueueInputCallback = { _, q, buf, _, _, _ in
    let n = Int(buf.pointee.mAudioDataByteSize) / 4
    let p = buf.pointee.mAudioData.bindMemory(to: Float.self, capacity: n)
    lock.lock(); all.append(contentsOf: UnsafeBufferPointer(start: p, count: n)); lock.unlock()
    AudioQueueEnqueueBuffer(q, buf, 0, nil)
}
var st = AudioQueueNewInput(&fmt, cb, nil, nil, nil, 0, &queue)
guard st == 0, let q = queue else { print("new input failed \(st)"); exit(1) }
var cfuid: CFString = uid as CFString
st = AudioQueueSetProperty(q, kAudioQueueProperty_CurrentDevice, &cfuid, UInt32(MemoryLayout<CFString>.size))
if st != 0 { print("set device failed \(st)"); exit(1) }
for _ in 0..<4 {
    var b: AudioQueueBufferRef?
    AudioQueueAllocateBuffer(q, 4800 * 8, &b)
    AudioQueueEnqueueBuffer(q, b!, 0, nil)
}
st = AudioQueueStart(q, nil)
if st != 0 { print("start failed \(st)"); exit(1) }
CFRunLoopRunInMode(.defaultMode, seconds, false)
AudioQueueStop(q, true)
lock.lock()
let frames = all.count / 2
print("frames \(frames)")
var i = 0
while i + 9600 <= all.count {
    let s = all[i..<i+9600]
    let peak = s.map { abs($0) }.max() ?? 0
    let rms = sqrt(s.map { $0 * $0 }.reduce(0, +) / Float(s.count))
    print(String(format: "%5.1fs peak %.4f rms %.4f", Double(i) / 96000, peak, rms))
    i += 9600
}
if let d = dump { _ = all.withUnsafeBufferPointer { FileManager.default.createFile(atPath: d, contents: Data(buffer: $0)) } }
