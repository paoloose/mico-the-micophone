RNNoise is a small neural network trained to tell speech from noise. werman's
*noise-suppression-for-voice* wraps it as a plugin. It removes fans, traffic and keyboard
noise while your voice stays clear, and adds about 30 ms of delay.

Measured on Mico's test bench (speech plus white noise at 10 dB SNR): noise in pauses drops
by 40 dB, speech by 0.3 dB, at 0.6 % of one CPU core.

## Install

```sh
mico plugin install rnnoise-lv2
```

Then drop **RNNoise** on the **Microphone → Mico Mic** cable. Mico downloads the reviewed
v1.22 build from its own GitHub release and checks its SHA-256 before installing it.

## Tips

- Put it before Input Sensitivity, so the gate reacts to your voice and not to the noise.
- **VAD Threshold** cuts audio the network thinks is not speech. Start at 0 and raise it only
  if noise slips through between words.
