# Installs Mico the Micophone on Windows 11 from its latest GitHub release.
#
#   irm https://raw.githubusercontent.com/paoloose/mico-the-micophone/main/scripts/install/install.ps1 | iex
#
# Downloads the setup program for this PC (x64 or ARM64), checks its SHA-256 against the
# release's checksums and runs it. Windows builds are a preview; if a release does not have
# Windows assets yet, this points you to the latest CI build.
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'

$repo = 'https://github.com/paoloose/mico-the-micophone'
$base = "$repo/releases/latest/download"
$cpu = if ($env:PROCESSOR_ARCHITECTURE -eq 'ARM64' -or $env:PROCESSOR_ARCHITEW6432 -eq 'ARM64') { 'arm64' } else { 'x86_64' }
$setup = "mico-windows-$cpu-setup.exe"
$sums = if ($cpu -eq 'arm64') { 'SHA256SUMS-windows-arm64' } else { 'SHA256SUMS-windows' }

function Say($text) { Write-Host "mico: $text" }

$dir = Join-Path ([IO.Path]::GetTempPath()) ("mico-install-" + [Guid]::NewGuid())
New-Item -ItemType Directory -Path $dir | Out-Null
try {
    try {
        Invoke-WebRequest -UseBasicParsing -Uri "$base/$sums" -OutFile (Join-Path $dir $sums)
    } catch {
        Say "Windows builds are a preview and are not on the release yet."
        Say "Download mico-windows-$cpu from the latest passing run and start its setup:"
        Say "$repo/actions/workflows/windows.yml"
        return
    }
    Say "downloading $setup"
    $exe = Join-Path $dir $setup
    Invoke-WebRequest -UseBasicParsing -Uri "$base/$setup" -OutFile $exe
    $line = Get-Content (Join-Path $dir $sums) | Where-Object { $_ -match "\s\*?$([regex]::Escape($setup))$" } | Select-Object -First 1
    if (-not $line) { throw "$setup is not in $sums" }
    $want = ($line -split '\s+')[0].ToLowerInvariant()
    $got = (Get-FileHash -Algorithm SHA256 $exe).Hash.ToLowerInvariant()
    if ($got -ne $want) { throw "$setup does not match its checksum; nothing was installed" }
    Say "starting the installer (it asks for administrator rights once)"
    Start-Process -FilePath $exe -Wait
    Say "done. Open Mico from the Start menu, then pick Mico Mic as your microphone."
} finally {
    Remove-Item -Recurse -Force $dir -ErrorAction SilentlyContinue
}
