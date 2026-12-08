Mico for macOS (preview)

1. Drag Mico to Applications.
2. Open "Install Mico Mic.pkg" once. It puts the Mico Mic driver in
   /Library/Audio/Plug-Ins/HAL (it asks for your password) and restarts Core Audio,
   which interrupts sound for a moment.
3. Open Mico, then pick "Mico Mic" as the microphone in your call app.

If macOS says Mico cannot be opened because it is from an unidentified developer,
right-click Mico and choose Open (preview builds may not be notarized).

To remove the driver:
  sudo rm -rf "/Library/Audio/Plug-Ins/HAL/Mico Mic.driver"
  sudo killall coreaudiod
