; Mico the Micophone for Windows: one installer with Mico and the usbip-win2 driver package
; that attaches Mico Mic (see docs/adr/0003-windows-virtual-mic.md).
; Built by scripts/package-windows.ps1, which defines Version, Stage, Out, InstallArch and OutputStem.

#ifndef Version
  #error Version is not defined: build with scripts/package-windows.ps1
#endif

[Setup]
AppId={{6F0D5C1A-6C2E-4C1B-9E0B-4D1C0A5E1C0F}
AppName=Mico the Micophone
AppVersion={#Version}
AppPublisher=Mico the Micophone
AppPublisherURL=https://github.com/paoloose/mico-the-micophone
VersionInfoProductName=Mico the Micophone
VersionInfoCompany=Mico the Micophone
VersionInfoDescription=Mico the Micophone Setup
DefaultDirName={autopf}\Mico
DefaultGroupName=Mico
DisableProgramGroupPage=yes
; Program Files and the usbip-win2 driver need an administrator, once
PrivilegesRequired=admin
; The bundled driver and application must match the native OS architecture.
ArchitecturesAllowed={#InstallArch}
ArchitecturesInstallIn64BitMode={#InstallArch}
; Application capture requires the build 20348 process loopback API.
MinVersion=10.0.20348
LicenseFile={#Stage}\Mico\LICENSE
OutputDir={#Out}
OutputBaseFilename={#OutputStem}
UninstallDisplayIcon={app}\mico-gui.exe
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
CloseApplications=yes

[Tasks]
Name: "autostart"; Description: "Start Mico when I sign in"; GroupDescription: "Startup:"
Name: "desktopicon"; Description: "Create a desktop shortcut"; GroupDescription: "Shortcuts:"; Flags: unchecked

[Files]
Source: "{#Stage}\Mico\*.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#Stage}\Mico\lilv-0.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#Stage}\Mico\plugins\*"; DestDir: "{app}\plugins"; Flags: ignoreversion recursesubdirs
Source: "{#Stage}\Mico\LICENSE"; DestDir: "{app}"
Source: "{#Stage}\Mico\licenses\*"; DestDir: "{app}\licenses"
Source: "{#Stage}\Mico\SHA256SUMS"; DestDir: "{app}"
Source: "{#Stage}\usbip-setup.exe"; DestDir: "{tmp}"; Flags: deleteafterinstall

[Icons]
Name: "{group}\Mico the Micophone"; Filename: "{app}\mico-gui.exe"
Name: "{autodesktop}\Mico the Micophone"; Filename: "{app}\mico-gui.exe"; Tasks: desktopicon

[Registry]
; the daemon starts at sign-in (it has no window; the Mico window connects to it)
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; ValueName: "Mico"; ValueData: """{app}\micod.exe"""; Tasks: autostart; Flags: uninsdeletevalue

[Run]
; usbip-win2's own installer: Microsoft-signed drivers; it briefly restarts the USB 3 hubs
Filename: "{tmp}\usbip-setup.exe"; Parameters: "/VERYSILENT /SUPPRESSMSGBOXES /NORESTART"; StatusMsg: "Installing the usbip-win2 driver for Mico Mic (USB devices restart briefly)..."; Check: not UsbipInstalled; Flags: waituntilterminated
Filename: "{app}\mico-gui.exe"; Description: "Open Mico"; Flags: postinstall nowait skipifsilent

[UninstallRun]
; the daemon detaches Mico Mic and puts back apps it moved when it stops
Filename: "{app}\mico.exe"; Parameters: "daemon stop"; Flags: runhidden waituntilterminated; RunOnceId: "StopMico"

[Code]
function UsbipInstalled: Boolean;
begin
  Result := FileExists(ExpandConstant('{commonpf64}\USBip\usbip.exe'));
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  Code: Integer;
begin
  { an older Mico still running holds its files: ask it to stop }
  if FileExists(ExpandConstant('{app}\mico.exe')) then
    Exec(ExpandConstant('{app}\mico.exe'), 'daemon stop', '', SW_HIDE, ewWaitUntilTerminated, Code);
  Result := '';
end;
