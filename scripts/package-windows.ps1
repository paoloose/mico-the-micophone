# Builds the native Windows installer: a release build of Mico,
# the usbip-win2 installer (pinned by checksum) and its license, packed with Inno Setup 6.
# Run on Windows x64 or ARM64 with native Rust and Inno Setup installed.
param([string]$Out = "dist")
$ErrorActionPreference = 'Stop'
Set-Location (Join-Path $PSScriptRoot '..')

. "$PSScriptRoot\windows\usbip-package.ps1"
$architecture = [System.Runtime.InteropServices.RuntimeInformation]::OSArchitecture.ToString().ToLower()
$cpu = switch ($architecture) {
    'x64' { 'x86_64' }
    'arm64' { 'arm64' }
    default { throw "Unsupported Windows architecture: $architecture" }
}
$rustCpu = if ($cpu -eq 'arm64') { 'aarch64' } else { $cpu }
$target = if ($env:CARGO_BUILD_TARGET) { $env:CARGO_BUILD_TARGET } else {
    ((& rustc -vV) | Where-Object { $_ -match '^host: ' }) -replace '^host: ', ''
}
if ($target -ne "$rustCpu-pc-windows-msvc") { throw "Packaging requires native MSVC Rust for $architecture, found $target" }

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
    $lilv = (& "$PSScriptRoot\windows\build-lilv.ps1" (Join-Path $stage 'lilv') -Architecture $architecture | Select-Object -Last 1)
    Copy-Item $lilv "$app\lilv-0.dll"
    Copy-Item (Join-Path (Split-Path $lilv) '*-COPYING') "$app\licenses\"

    $usbip = Join-Path $stage 'usbip-setup.exe'
    $usbipLicense = Save-UsbipInstaller -Architecture $architecture -Path $usbip
    Invoke-WebRequest $usbipLicense -OutFile "$app\licenses\usbip-win2-LICENSE.txt"

    $iscc = @("${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe", "$env:ProgramFiles\Inno Setup 6\ISCC.exe") |
        Where-Object { Test-Path $_ } | Select-Object -First 1
    if (-not $iscc) { throw 'Inno Setup 6 is not installed' }
    New-Item -ItemType Directory -Force $Out | Out-Null
    $outDir = (Resolve-Path $Out).Path
    $installArch = if ($architecture -eq 'arm64') { 'arm64' } else { 'x64os' }
    $stem = "mico-windows-$cpu-setup"
    & $iscc "/DVersion=$version" "/DStage=$stage" "/DOut=$outDir" "/DInstallArch=$installArch" "/DOutputStem=$stem" packaging\windows\mico.iss
    if ($LASTEXITCODE -ne 0) { throw 'Inno Setup failed' }
    $setup = Join-Path $outDir "$stem.exe"
    $sum = (Get-FileHash $setup -Algorithm SHA256).Hash.ToLower()
    $checksumName = if ($architecture -eq 'arm64') { 'SHA256SUMS-windows-arm64' } else { 'SHA256SUMS-windows' }
    "$sum  $stem.exe" | Set-Content -Encoding ascii (Join-Path $outDir $checksumName)
    Write-Host "Built $setup (Mico $version)"
} finally {
    Remove-Item -Recurse -Force $stage -ErrorAction SilentlyContinue
}
