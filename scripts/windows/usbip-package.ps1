# The native usbip-win2 installer and its license are shared by CI and Mico packaging.
function Save-UsbipInstaller(
    [ValidateSet('x64', 'arm64')][string]$Architecture,
    [string]$Path
) {
    $version = '0.9.8.1'
    $hashes = @{
        x64 = '38cad6d4432b52d5bb9409d9ad03b72fdffc4ada4cd3a48fbeca1a2752a8518a'
        arm64 = 'cab7ff97f79275eeb5c5b8bb2eb3111ff6b6c4eead07d9bec9be5bd1e3a35800'
    }
    $url = "https://github.com/vadimgrn/usbip-win2/releases/download/v.$version/USBip-$version-$Architecture.exe"
    Invoke-WebRequest $url -OutFile $Path
    $hash = (Get-FileHash $Path -Algorithm SHA256).Hash.ToLower()
    if ($hash -ne $hashes[$Architecture]) { throw "usbip-win2 installer checksum $hash" }
    "https://raw.githubusercontent.com/vadimgrn/usbip-win2/v.$version/LICENSE.txt"
}
