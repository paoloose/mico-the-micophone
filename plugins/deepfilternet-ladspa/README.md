DeepFilterNet is a neural network for full-band noise suppression. It removes noise that
RNNoise leaves behind, such as a vacuum cleaner, a crying baby or a mechanical keyboard, and
it runs entirely on your computer.

The library also contains **DeepFilter Stereo**. Mico lists both once it is installed.

## Install

```sh
mico plugin install deepfilternet-ladspa
```

Then drop **DeepFilter Mono** on the **Microphone → Mico Mic** cable.

## Controls

- **Attenuation Limit (dB)**: how much noise to remove. 100 removes everything it can.
  Lower values, like the **Gentle** preset's 18 dB, keep a little room tone and sound more
  natural.
- **Min / Max processing threshold**: the levels between which it processes. The defaults
  suit most voices.

It needs more CPU than RNNoise. Check `mico fx` for its cost on your machine.
