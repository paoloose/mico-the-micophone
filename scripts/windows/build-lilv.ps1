# Builds the lilv that Mico ships on Windows (lilv-0.dll next to mico-fx-host.exe), so LV2
# plugins work: serd, sord, sratom and zix compiled in, only lilv's API exported. Sources are
# pinned by SHA-256, as in scripts/macos/build-lilv.sh. Needs Visual Studio's C compiler
# (found with vswhere) and 7-Zip (for .tar.xz). Prints the DLL's path.
#
#   powershell scripts/windows/build-lilv.ps1 <out-dir>
param(
    [Parameter(Mandatory)][string]$Out,
    [ValidateSet('x64', 'arm64')][string]$Architecture = 'x64'
)
$ErrorActionPreference = 'Stop'

$lilv = '0.24.26'; $serd = '0.32.4'; $sord = '0.16.18'; $sratom = '0.6.18'; $zix = '0.6.2'; $lv2 = '1.18.10'
New-Item -ItemType Directory -Force $Out | Out-Null
$Out = (Resolve-Path $Out).Path
$key = Join-Path $Out "lilv-$lilv-$Architecture"
$dll = Join-Path $key 'lilv-0.dll'
$versions = [ordered]@{ lilv = $lilv; serd = $serd; sord = $sord; sratom = $sratom; zix = $zix; lv2 = $lv2 }
$missingNotices = $versions.Keys | Where-Object { -not (Test-Path (Join-Path $key "$_-COPYING")) }
if ((Test-Path $dll) -and -not $missingNotices) { Write-Output $dll; return }

$work = Join-Path ([IO.Path]::GetTempPath()) "mico-lilv-$PID"
New-Item -ItemType Directory -Force $work | Out-Null
try {
    function Fetch($url, $sha) {
        $file = Join-Path $work ([IO.Path]::GetFileName($url))
        Invoke-WebRequest $url -OutFile $file
        $got = (Get-FileHash $file -Algorithm SHA256).Hash.ToLower()
        if ($got -ne $sha) { throw "checksum mismatch: $url" }
        & 7z x -y "-o$work" $file | Out-Null
        # LICENSES/ holds symlinks to COPYING, which 7-Zip refuses on Windows; COPYING is enough
        & 7z x -y "-o$work" '-xr!LICENSES' ($file -replace '\.xz$', '') | Out-Null
        if ($LASTEXITCODE -ne 0) { throw "cannot unpack $url" }
    }
    Fetch "https://download.drobilla.net/lilv-$lilv.tar.xz" 22feed30bc0f952384a25c2f6f4b04e6d43836408798ed65a8a934c055d5d8ac
    Fetch "https://download.drobilla.net/serd-$serd.tar.xz" cbefb569e8db686be8c69cb3866a9538c7cb055e8f24217dd6a4471effa7d349
    Fetch "https://download.drobilla.net/sord-$sord.tar.xz" 4f398b635894491a4774b1498959805a08e11734c324f13d572dea695b13d3b3
    Fetch "https://download.drobilla.net/sratom-$sratom.tar.xz" 4c6a6d9e0b4d6c01cc06a8849910feceb92e666cb38779c614dd2404a9931e92
    Fetch "https://download.drobilla.net/zix-$zix.tar.xz" 4bc771abf4fcf399ea969a1da6b375f0117784f8fd0e2db356a859f635f616a7
    Fetch "https://lv2plug.in/spec/lv2-$lv2.tar.xz" 78c51bcf21b54e58bb6329accbb4dae03b2ed79b520f9a01e734bd9de530953f

    $z = "$work\zix-$zix"; $s = "$work\serd-$serd"; $o = "$work\sord-$sord"
    $r = "$work\sratom-$sratom"; $l = "$work\lilv-$lilv"
    # lilv_config.h sets the version and the Windows LV2 path (%APPDATA%\LV2 and Common Files)
    $groups = [ordered]@{
        zix = @(Get-ChildItem "$z\src\*.c", "$z\src\win32\*.c")
        serd = @('base64', 'byte_source', 'env', 'n3', 'node', 'reader', 'string', 'system', 'uri', 'writer' |
            ForEach-Object { Get-Item "$s\src\$_.c" })
        sord = @(Get-Item "$o\src\sord.c", "$o\src\syntax.c")
        sratom = @(Get-Item "$r\src\sratom.c")
        lilv = @(Get-ChildItem "$l\src\*.c")
    }
    $common = @('/nologo', '/c', '/O2', '/w', '/MD',
        '/DZIX_STATIC', '/DSERD_STATIC', '/DSORD_STATIC', '/DSRATOM_STATIC', '/DLILV_INTERNAL',
        '/D_CRT_SECURE_NO_WARNINGS') +
        @("$z\include", "$z\src", "$s\include", "$s\src", "$o\include", "$o\src", "$r\include",
            "$l\include", "$l\src", "$work\lv2-$lv2\include" | ForEach-Object { "/I`"$_`"" })
    # one object folder per project: zix and serd both have system.c, serd and lilv node.c
    $steps = @()
    foreach ($name in $groups.Keys) {
        $objdir = Join-Path $work "obj\$name"
        New-Item -ItemType Directory -Force $objdir | Out-Null
        $rspFile = Join-Path $work "$name.rsp"
        ($common + @("/Fo:`"$objdir\\`"") + @($groups[$name] | ForEach-Object { "`"$($_.FullName)`"" })) |
            Set-Content -Encoding ascii $rspFile
        $steps += "cl @`"$rspFile`""
    }
    $linkRsp = Join-Path $work 'link.rsp'
    $vs = & "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe" -latest -products * -property installationPath
    $vcvars = Join-Path $vs 'VC\Auxiliary\Build\vcvarsall.bat'
    if (-not (Test-Path $vcvars)) { throw 'Visual Studio C++ tools not found' }
    # the compiler's messages to the console: the output is only the DLL's path
    cmd /c "`"$vcvars`" $Architecture >nul && $($steps -join ' && ')" | Out-Host
    if ($LASTEXITCODE -ne 0) { throw 'compiling lilv failed' }
    # the objects exist now: list them for the linker
    (@('/nologo', '/DLL', "/OUT:`"$work\lilv-0.dll`"") +
        @(Get-ChildItem "$work\obj" -Recurse -Filter *.obj | ForEach-Object { "`"$($_.FullName)`"" })) |
        Set-Content -Encoding ascii $linkRsp
    cmd /c "`"$vcvars`" $Architecture >nul && link @`"$linkRsp`"" | Out-Host
    if ($LASTEXITCODE -ne 0) { throw 'linking lilv failed' }
    New-Item -ItemType Directory -Force $key | Out-Null
    Copy-Item "$work\lilv-0.dll" $dll
    foreach ($name in $versions.Keys) {
        Copy-Item "$work\$name-$($versions[$name])\COPYING" (Join-Path $key "$name-COPYING")
    }
    Write-Output $dll
} finally {
    Remove-Item -Recurse -Force $work -ErrorAction SilentlyContinue
}
