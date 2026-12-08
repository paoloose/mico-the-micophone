Mico for macOS (preview)

1. Drag Mico to Applications.
2. Open "Install Mico Mic.pkg" once. It puts the Mico Mic driver in
   /Library/Audio/Plug-Ins/HAL (it asks for your password) and restarts Core Audio,
   which interrupts sound for a moment.
3. Open Mico, then pick "Mico Mic" as the microphone in your call app.

Preview builds are not notarized by Apple, so macOS refuses them the first time
("Apple could not verify Mico is free of malware"). To open one anyway:
  1. Click Done in that message.
  2. Open System Settings > Privacy & Security, scroll down, and click "Open Anyway"
     next to the line about Mico. Confirm with your password.
  The installer package needs the same step. Or, in Terminal, before opening:
  xattr -dr com.apple.quarantine /Applications/Mico.app "/Volumes/Mico "*"/Install Mico Mic.pkg"

To remove the driver:
  sudo rm -rf "/Library/Audio/Plug-Ins/HAL/Mico Mic.driver"
  sudo killall coreaudiod
