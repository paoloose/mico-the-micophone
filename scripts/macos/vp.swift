// Records a device through the VoiceProcessingIO unit, as browsers (WebKit), FaceTime and
// most call apps do, and prints peak/RMS every half second. Voice processing cancels
// whatever the device itself plays back, and macOS ducks other apps' output meanwhile:
// what reaches a call can differ from what a plain recorder (rec.swift) gets.
//
//   swiftc -O vp.swift -o vp && ./vp <device UID> <seconds>
import AudioToolbox
import CoreAudio
import Foundation
let args = CommandLine.arguments
let uid = args[1]; let secs = Double(args[2]) ?? 5
func deviceID(_ uid: String) -> AudioDeviceID {
    var addr = AudioObjectPropertyAddress(mSelector: kAudioHardwarePropertyTranslateUIDToDevice, mScope: kAudioObjectPropertyScopeGlobal, mElement: kAudioObjectPropertyElementMain)
    var cf = uid as CFString; var id = AudioDeviceID(0); var size = UInt32(4)
    _ = withUnsafePointer(to: &cf) { AudioObjectGetPropertyData(AudioObjectID(kAudioObjectSystemObject), &addr, UInt32(MemoryLayout<CFString>.size), $0, &size, &id) }
    return id
}
var desc = AudioComponentDescription(componentType: kAudioUnitType_Output, componentSubType: kAudioUnitSubType_VoiceProcessingIO, componentManufacturer: kAudioUnitManufacturer_Apple, componentFlags: 0, componentFlagsMask: 0)
let comp = AudioComponentFindNext(nil, &desc)!
var unitOpt: AudioUnit?; AudioComponentInstanceNew(comp, &unitOpt); let unit = unitOpt!
var one: UInt32 = 1
print("enable input", AudioUnitSetProperty(unit, kAudioOutputUnitProperty_EnableIO, kAudioUnitScope_Input, 1, &one, 4))
var dev = deviceID(uid)
print("device", dev, AudioUnitSetProperty(unit, kAudioOutputUnitProperty_CurrentDevice, kAudioUnitScope_Global, 1, &dev, 4))
var fmt = AudioStreamBasicDescription(mSampleRate: 48000, mFormatID: kAudioFormatLinearPCM, mFormatFlags: kAudioFormatFlagIsFloat | kAudioFormatFlagIsPacked, mBytesPerPacket: 4, mFramesPerPacket: 1, mBytesPerFrame: 4, mChannelsPerFrame: 1, mBitsPerChannel: 32, mReserved: 0)
print("format", AudioUnitSetProperty(unit, kAudioUnitProperty_StreamFormat, kAudioUnitScope_Output, 1, &fmt, UInt32(MemoryLayout<AudioStreamBasicDescription>.size)))
print("out format", AudioUnitSetProperty(unit, kAudioUnitProperty_StreamFormat, kAudioUnitScope_Input, 0, &fmt, UInt32(MemoryLayout<AudioStreamBasicDescription>.size)))
final class St { var peak: Float = 0; var sum: Double = 0; var n = 0; var unit: AudioUnit?; var buf = [Float](repeating: 0, count: 8192); let lock = NSLock() }
let st = St(); st.unit = unit
var cb = AURenderCallbackStruct(inputProc: { ref, flags, ts, bus, frames, _ in
    let st = Unmanaged<St>.fromOpaque(ref).takeUnretainedValue()
    return st.buf.withUnsafeMutableBufferPointer { p -> OSStatus in
        var abl = AudioBufferList(mNumberBuffers: 1, mBuffers: AudioBuffer(mNumberChannels: 1, mDataByteSize: frames * 4, mData: UnsafeMutableRawPointer(p.baseAddress!)))
        let s = AudioUnitRender(st.unit!, flags, ts, 1, frames, &abl)
        if s != 0 { return s }
        st.lock.lock(); for i in 0..<Int(frames) { let v = p[i]; st.peak = max(st.peak, abs(v)); st.sum += Double(v*v) }; st.n += Int(frames); st.lock.unlock()
        return 0
    }
}, inputProcRefCon: Unmanaged.passUnretained(st).toOpaque())
print("callback", AudioUnitSetProperty(unit, kAudioOutputUnitProperty_SetInputCallback, kAudioUnitScope_Global, 0, &cb, UInt32(MemoryLayout<AURenderCallbackStruct>.size)))
// silent playback side
var rcb = AURenderCallbackStruct(inputProc: { _, _, _, _, _, abl in
    let l = UnsafeMutableAudioBufferListPointer(abl!); for b in l { memset(b.mData, 0, Int(b.mDataByteSize)) }; return 0 }, inputProcRefCon: nil)
AudioUnitSetProperty(unit, kAudioUnitProperty_SetRenderCallback, kAudioUnitScope_Input, 0, &rcb, UInt32(MemoryLayout<AURenderCallbackStruct>.size))
print("init", AudioUnitInitialize(unit), "start", AudioOutputUnitStart(unit))
let t0 = Date()
while Date().timeIntervalSince(t0) < secs {
    Thread.sleep(forTimeInterval: 0.5)
    st.lock.lock(); let rms = st.n > 0 ? sqrt(st.sum / Double(st.n)) : 0
    print(String(format: "%4.1fs peak %.4f rms %.4f frames %d", Date().timeIntervalSince(t0), st.peak, rms, st.n)); st.peak = 0; st.sum = 0; st.n = 0; st.lock.unlock()
}
AudioOutputUnitStop(unit)
