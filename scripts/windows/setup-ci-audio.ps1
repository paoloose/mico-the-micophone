# GitHub's Windows Server runners start with audio and desktop microphone access disabled.
$ErrorActionPreference = 'Stop'
Set-Service AudioEndpointBuilder -StartupType Automatic
Set-Service Audiosrv -StartupType Automatic
Start-Service AudioEndpointBuilder
Start-Service Audiosrv
Get-Service AudioEndpointBuilder, Audiosrv | Format-Table -AutoSize

$store = 'SOFTWARE\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore\microphone'
foreach ($key in "HKLM:\$store", "HKCU:\$store", "HKCU:\$store\NonPackaged") {
    New-Item -Path $key -Force | Out-Null
    Set-ItemProperty -Path $key -Name Value -Value Allow
}
