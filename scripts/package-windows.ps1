# Builds the Windows installer (dist\mico-windows-x86_64-setup.exe): a release build of Mico,
# the usbip-win2 installer (pinned by checksum) and its license, packed with Inno Setup 6.
# Run on Windows x64 with Rust and Inno Setup installed (GitHub's Windows runners have both).
param([string]$Out = "dist")
$ErrorActionPreference = 'Stop'
Set-Location (Join-Path $PSScriptRoot '..')

$UsbipVersion = '0.9.8.1'
$UsbipUrl = "https://github.com/vadimgrn/usbip-win2/releases/download/v.$UsbipVersion/USBip-$UsbipVersion-x64.exe"
$UsbipSha256 = '38cad6d4432b52d5bb9409d9ad03b72fdffc4ada4cd3a48fbeca1a2752a8518a'
$UsbipLicense = "https://raw.githubusercontent.com/vadimgrn/usbip-win2/v.$UsbipVersion/LICENSE.txt"

$stage = Join-Path ([IO.Path]::GetTempPath()) "mico-package-$PID"
New-Item -ItemType Directory -Force $stage | Out-Null
$app = Join-Path $stage 'Mico'
try {
    cargo xtask build app $app --release
    if ($LASTEXITCODE -ne 0) { throw 'building Mico failed' }
    $version = ((& "$app\mico.exe" --version) -split ' ')[1]
    if ($env:RELEASE_TAG -and $env:RELEASE_TAG -ne "v$version") {
        throw "Tag $($env:RELEASE_TAG) does not match Mico v$version"
    }
    Copy-Item LICENSE "$app\LICENSE"
    New-Item -ItemType Directory -Force "$app\licenses" | Out-Null
    Copy-Item crates\mico-gui\assets\emoji\Noto-LICENSE, crates\mico-gui\assets\emoji\Unicode-LICENSE "$app\licenses\"

    # lilv for LV2 plugins, next to the effects host
    $lilv = (& "$PSScriptRoot\windows\build-lilv.ps1" (Join-Path $stage 'lilv') | Select-Object -Last 1)
    Copy-Item $lilv "$app\lilv-0.dll"
    Copy-Item (Join-Path (Split-Path $lilv) 'lilv-COPYING') "$app\licenses\lilv-COPYING"

    $usbip = Join-Path $stage 'usbip-setup.exe'
    Invoke-WebRequest $UsbipUrl -OutFile $usbip
    $hash = (Get-FileHash $usbip -Algorithm SHA256).Hash.ToLower()
    if ($hash -ne $UsbipSha256) { throw "usbip-win2 installer checksum $hash" }
    Invoke-WebRequest $UsbipLicense -OutFile "$app\licenses\usbip-win2-LICENSE.txt"

    $iscc = @("${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe", "$env:ProgramFiles\Inno Setup 6\ISCC.exe") |
        Where-Object { Test-Path $_ } | Select-Object -First 1
    if (-not $iscc) { throw 'Inno Setup 6 is not installed' }
    New-Item -ItemType Directory -Force $Out | Out-Null
    $outDir = (Resolve-Path $Out).Path
    & $iscc "/DVersion=$version" "/DStage=$stage" "/DOut=$outDir" packaging\windows\mico.iss
    if ($LASTEXITCODE -ne 0) { throw 'Inno Setup failed' }
    $setup = Join-Path $outDir 'mico-windows-x86_64-setup.exe'
    $sum = (Get-FileHash $setup -Algorithm SHA256).Hash.ToLower()
    "$sum  mico-windows-x86_64-setup.exe" | Set-Content -Encoding ascii (Join-Path $outDir 'SHA256SUMS-windows')
    Write-Host "Built $setup (Mico $version)"
} finally {
    Remove-Item -Recurse -Force $stage -ErrorAction SilentlyContinue
}
