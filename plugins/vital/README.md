Vital is a free wavetable synthesizer. In Mico it plays notes from the **Keyboard** module,
and it is the carrier that turns your voice into a robot through the **Vocoder**.

## Install

Vital's builds cannot be redistributed, so download Vital Basic from its website and put
the VST3 bundle in `~/.vst3/Vital.vst3` (on Linux). Then run `mico plugins --rescan`.

## Make a voice vocoder

1. On the Patch, type **Vital** and press Enter.
2. In the Vital module, choose **Set up voice vocoder**. A Vocoder appears: your mic feeds
   **Voice**, Vital feeds **Carrier**, and the result goes to your headphones.
3. Pick a **Carrier note** and click **Play**.
4. Connect **Vocoder → Mico Mic** to send it to the call.
