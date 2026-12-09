# ADR 0003: Mico Mic on Windows is a USB device over USB/IP

Status: accepted (December 2026), after the Windows CI proof passed
(`.github/workflows/windows.yml`, job `proof`, on Windows Server 2025). usbip-win2 attached
Mico, and Windows made `Mico Mic (Mico)` and `Speakers (Mico)` 0.5 s later. A 750 Hz tone
recorded from Mico Mic at rms 0.3535 (0.3536 sent) and 749.6 Hz. Windows read Mico Mic in
URBs of 10 packets (10 ms) and kept 12 queued; the audio is taken when each URB completes,
so the queue adds no delay. Two seconds played to the sink arrived as 387,840 bytes.

## Why

Windows creates a microphone only through a kernel audio driver, and loads only drivers
Microsoft signed. Signing one ourselves needs a paid EV certificate and a Partner Center
account, and the alternative, test-signing mode, makes users turn off a security feature.
Mico takes neither path. It also does not depend on another vendor's license: VB-CABLE is
signed, but bundling it needs VB-Audio's agreement, and the open-source VirtualDrivers
"Virtual Audio Driver" still needs test signing.

## Decision

Mico presents itself as a **USB audio device over USB/IP**:

- The daemon serves the device on `127.0.0.1:3240` (`crates/mico-usbip-mic`). It only accepts
  connections from the same machine. The device is a full-speed USB Audio Class 1 device
  with two endpoints, both 48 kHz 16-bit stereo:
  - **Mico Mic**, a microphone (isochronous IN): what the patch sends to Mico Mic;
  - **Mico App Sink**, a speaker that plays nothing (isochronous OUT): Only to Mico moves an
    app here, and process loopback still brings its sound into Mico.
- **usbip-win2** attaches it. That project is BSD-2 licensed, its drivers are WHLK
  certified or attestation signed, and it supports Windows 10 1903+ and 11. Mico's
  installer bundles usbip-win2 and keeps its notice.
- Windows' own USB audio driver (`usbaudio.sys`) then makes the endpoints. **No driver of
  Mico's own exists, and none is signed.**

The device keeps time like hardware: a URB of N one-millisecond packets completes when N
milliseconds have passed on Mico's clock. The audio for each URB is taken when it completes.
Later, the Windows backend runs the engine from this clock, like the Mico Mic driver's
device clock on macOS.

The Microsoft Store app "Virtual Cables" makes cables the same way, through a virtual USB
audio device attached by usbip-win2, which shows the approach works.

## Costs

- Installing usbip-win2 needs administrator rights once, and briefly restarts the USB 3
  hubs.
- Latency is that of a USB microphone plus a local TCP hop: Windows queues a few URBs of
  several milliseconds each. The proof measures it.
- The device uses a pid.codes *test* product id (`1209:0001`). A project id from pid.codes
  (free for open-source projects) replaces it before a release.
