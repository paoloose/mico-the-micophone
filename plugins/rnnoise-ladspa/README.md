The LADSPA build of RNNoise, for hosts and systems without LV2. It filters the same way as
the LV2 build of RNNoise: background noise drops by about 40 dB in pauses while
speech stays clear.

## Install

```sh
mico plugin install rnnoise-ladspa
```

## Latency

Its default *Retroactive VAD Grace* of 100 ms adds 100 ms of look-ahead. The **Lower
latency** preset sets it to 0, for about 30 ms in total:

```sh
mico fx add "RNNoise (LADSPA)" --preset lower-latency
```
