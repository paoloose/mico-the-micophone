Input Sensitivity is the voice gate you know from Discord. While you talk, your voice passes
through untouched. When you stop, the gate closes, and keyboard clicks, fans and the room
stay out of the call.

## Controls

- **Threshold**: how loud you need to be to open the gate, in dB. Turn on **Test mic** in the
  Microphone module and watch the meter while you talk and while you stay quiet, then set the
  threshold between the two.
- **Automatic**: Mico follows the noise in your room and sets the threshold for you.

## Use it

Input Sensitivity ships with Mico. On the Patch, type **Input Sensitivity** and drop it on the
**Microphone → Mico Mic** cable. From a terminal:

```sh
mico fx add "Input Sensitivity" --preset automatic
mico fx set input-sensitivity threshold -45
```
