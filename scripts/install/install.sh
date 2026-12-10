#!/bin/sh
# Installs Mico the Micophone from its latest GitHub release.
#
#   curl -fsSL https://raw.githubusercontent.com/paoloose/mico-the-micophone/main/scripts/install/install.sh | sh
#
# Linux: the .deb (apt) or .rpm (dnf, zypper) when you have sudo, otherwise the portable
# tarball in ~/.local. macOS: the disk image's installer. The download's SHA-256 is checked
# against the release's checksums before anything is installed.
# MICO_INSTALL=tarball forces the portable build; MICO_PREFIX changes where it goes.
set -eu

REPO="https://github.com/paoloose/mico-the-micophone"
BASE="$REPO/releases/latest/download"

say() { printf '\033[1mmico:\033[0m %s\n' "$*"; }
die() { printf '\033[1;31mmico:\033[0m %s\n' "$*" >&2; exit 1; }
have() { command -v "$1" >/dev/null 2>&1; }

if have curl; then
    fetch() { curl -fL --proto '=https' --tlsv1.2 --progress-bar -o "$2" "$1"; }
elif have wget; then
    fetch() { wget -q --https-only -O "$2" "$1"; }
else
    die "install curl or wget first"
fi

sha256() {
    if have sha256sum; then sha256sum "$1" | cut -d' ' -f1
    elif have shasum; then shasum -a 256 "$1" | cut -d' ' -f1
    else die "no sha256sum or shasum to verify the download"
    fi
}

# verify FILE NAME SUMS: SUMS lists "<hash>  NAME" lines.
verify() {
    want=$(grep "  $2\$" "$3" | cut -d' ' -f1 | head -n1)
    [ -n "$want" ] || die "$2 is not in the release checksums"
    [ "$(sha256 "$1")" = "$want" ] || die "$2 does not match its checksum; nothing was installed"
}

as_root() {
    if [ "$(id -u)" = 0 ]; then "$@"
    elif have sudo; then sudo "$@"
    else return 1
    fi
}

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT INT TERM

install_linux() {
    [ "$(uname -m)" = x86_64 ] || die "Mico's Linux builds are for x86-64; build from source: $REPO#building"
    have pipewire || have pw-cli || say "Mico needs PipeWire; your desktop may not be running it."
    fetch "$BASE/SHA256SUMS" "$tmp/SHA256SUMS"
    kind=${MICO_INSTALL:-}
    if [ -z "$kind" ]; then
        if have apt-get && (have sudo || [ "$(id -u)" = 0 ]); then kind=deb
        elif (have dnf || have zypper) && (have sudo || [ "$(id -u)" = 0 ]); then kind=rpm
        else kind=tarball
        fi
    fi
    case $kind in
    deb)
        f=mico-linux-amd64.deb
        say "downloading $f"
        fetch "$BASE/$f" "$tmp/$f" && verify "$tmp/$f" "$f" "$tmp/SHA256SUMS"
        as_root apt-get install -y "$tmp/$f"
        ;;
    rpm)
        f=mico-linux-x86_64.rpm
        say "downloading $f"
        fetch "$BASE/$f" "$tmp/$f" && verify "$tmp/$f" "$f" "$tmp/SHA256SUMS"
        if have dnf; then as_root dnf install -y "$tmp/$f"; else as_root zypper --non-interactive install "$tmp/$f"; fi
        ;;
    tarball)
        f=mico-linux-x86_64.tar.gz
        prefix=${MICO_PREFIX:-$HOME/.local}
        say "downloading $f"
        fetch "$BASE/$f" "$tmp/$f" && verify "$tmp/$f" "$f" "$tmp/SHA256SUMS"
        mkdir -p "$prefix/lib" "$prefix/bin"
        rm -rf "$prefix/lib/mico.new"
        mkdir "$prefix/lib/mico.new"
        tar -xzf "$tmp/$f" -C "$prefix/lib/mico.new" --strip-components=1
        rm -rf "$prefix/lib/mico"
        mv "$prefix/lib/mico.new" "$prefix/lib/mico"
        ln -sf "$prefix/lib/mico/mico" "$prefix/bin/mico"
        ln -sf "$prefix/lib/mico/mico-gui" "$prefix/bin/mico-gui"
        case ":$PATH:" in *":$prefix/bin:"*) ;; *) say "add $prefix/bin to your PATH" ;; esac
        ;;
    *) die "MICO_INSTALL must be deb, rpm or tarball" ;;
    esac
    say "installed. Open Mico from your applications, or run: mico-gui"
}

install_macos() {
    f=mico-macos.dmg
    say "downloading $f (Apple silicon and Intel)"
    fetch "$BASE/$f" "$tmp/$f"
    fetch "$BASE/$f.sha256" "$tmp/$f.sha256"
    want=$(cut -d' ' -f1 "$tmp/$f.sha256")
    [ "$(sha256 "$tmp/$f")" = "$want" ] || die "$f does not match its checksum; nothing was installed"
    mnt="$tmp/mnt"
    mkdir "$mnt"
    hdiutil attach -nobrowse -quiet -mountpoint "$mnt" "$tmp/$f"
    say "opening the installer: it needs your password once"
    sudo installer -pkg "$mnt/Install Mico.pkg" -target / || { hdiutil detach -quiet "$mnt"; die "the installer did not finish"; }
    hdiutil detach -quiet "$mnt"
    say "installed. Mico is in your Applications folder."
}

case $(uname -s) in
Linux) install_linux ;;
Darwin) install_macos ;;
*) die "on Windows, run in PowerShell: irm https://raw.githubusercontent.com/paoloose/mico-the-micophone/main/scripts/install/install.ps1 | iex" ;;
esac
