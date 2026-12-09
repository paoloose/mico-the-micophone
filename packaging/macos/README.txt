Mico for macOS (preview)

Open "Install Mico.pkg". It puts Mico in Applications and the Mico Mic virtual
microphone in /Library/Audio/Plug-Ins/HAL (it asks for your password), restarts
Core Audio (sound stops for a moment), and opens Mico. Allow the microphone when
Mico asks, then pick "Mico Mic" as the microphone in your call app.

Preview builds are not notarized by Apple, so macOS refuses the installer the
first time ("Apple could not verify..."). To open it anyway:
  1. Click Done in that message.
  2. Open System Settings > Privacy & Security, scroll down, and click
     "Open Anyway" next to the line about "Install Mico.pkg".
  Or, in Terminal: xattr -d com.apple.quarantine "/Volumes/Mico "*"/Install Mico.pkg"
Mico itself then opens without this step.

Included: the Input Sensitivity and Mico Delay effects, RNNoise noise suppression
(werman/noise-suppression-for-voice, GPL-3.0), and lilv for LV2 plugins.

To remove Mico, in Terminal:
  sudo rm -rf /Applications/Mico.app "/Library/Audio/Plug-Ins/HAL/Mico Mic.driver"
  sudo killall coreaudiod
Your clips and settings stay in ~/Library/Application Support/mico.
