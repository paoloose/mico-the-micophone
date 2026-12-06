#!/bin/sh
# Private desktop sessions for testing Mico's windows under a real window manager, without
# touching your own display.
#
#   sh scripts/desktop-session.sh x11 DIR       # Xvfb :77 + i3     → DISPLAY=:77
#   sh scripts/desktop-session.sh wayland DIR   # Xvfb :78 + weston → WAYLAND_DISPLAY=wayland-mico
#   sh scripts/desktop-session.sh stop DIR
#
# MICO_SCREEN=WxH sets the screen size (default 1600x1000; Wayland's output is 40 px smaller
# each way so weston's own window fits). MICO_X_DISPLAY overrides the X display number.
#
# Prints the environment to use, e.g. `eval "$(sh scripts/desktop-session.sh x11 /tmp/s)"`.
# Drive windows with xdotool on the Xvfb display (for Wayland, weston forwards the input) and
# take screenshots with `DISPLAY=:77 import -window root shot.png` (:78 for Wayland).
#
# Wayland needs weston. Without a system weston, the script unpacks Debian's weston packages
# into DIR/weston (apt-get download + dpkg-deb -x: nothing is installed system-wide).
set -eu
mode=${1:?x11, wayland or stop}
dir=$(mkdir -p "${2:?state directory}" && cd "$2" && pwd)
screen=${MICO_SCREEN:-1600x1000}
screen_w=${screen%x*}
screen_h=${screen#*x}

start_xvfb() {
    case $1 in ''|*[!0-9]*) echo "Expected a numeric X display" >&2; exit 2 ;; esac
    if [ -e "/tmp/.X11-unix/X$1" ]; then
        echo "Display :$1 already has a socket; choose another with MICO_X_DISPLAY" >&2
        exit 1
    fi
    Xvfb ":$1" -screen 0 "${screen}x24" >"$dir/xvfb-$1.log" 2>&1 &
    pid=$!
    echo "$pid" >>"$dir/pids"
    i=0
    until [ -e "/tmp/.X11-unix/X$1" ]; do
        if ! kill -0 "$pid" 2>/dev/null || [ "$i" -ge 50 ]; then
            echo "Xvfb did not start on :$1; see $dir/xvfb-$1.log" >&2
            exit 1
        fi
        sleep 0.1
        i=$((i + 1))
    done
}

case $mode in
x11)
    display=${MICO_X_DISPLAY:-77}
    start_xvfb "$display"
    printf 'font pango:monospace 9\nipc-socket %s/i3.sock\ndefault_border normal\n' \
        "$dir" >"$dir/i3.conf"
    DISPLAY=":$display" i3 -c "$dir/i3.conf" >"$dir/i3.log" 2>&1 &
    echo $! >>"$dir/pids"
    sleep 1
    echo "export DISPLAY=:$display; unset WAYLAND_DISPLAY; export MICO_I3_SOCK=$dir/i3.sock"
    ;;
wayland)
    root=$dir/weston/root
    if command -v weston >/dev/null; then
        weston=weston
    else
        if [ ! -x "$root/usr/bin/weston" ]; then
            mkdir -p "$dir/weston/debs"
            (cd "$dir/weston/debs" && apt-get download -q weston libweston-16-0 libseat1 \
                libneatvnc1 libaml1 libturbojpeg0 libfreerdp-server3-3 >&2)
            for d in "$dir"/weston/debs/*.deb; do dpkg-deb -x "$d" "$root"; done
        fi
        lib=$root/usr/lib/x86_64-linux-gnu
        export LD_LIBRARY_PATH="$lib:$lib/weston:$lib/libweston-16"
        map=""
        for f in "$lib"/libweston-16/*.so "$lib"/weston/*.so "$root"/usr/libexec/weston-*; do
            map="$map$(basename "$f")=$f;"
        done
        export WESTON_MODULE_MAP="$map"
        weston=$root/usr/bin/weston
    fi
    display=${MICO_X_DISPLAY:-78}
    start_xvfb "$display"
    mkdir -p "$dir/run"
    chmod 700 "$dir/run"
    printf '[core]\nxwayland=false\n[shell]\npanel-position=none\nbackground-color=0xff202020\n' >"$dir/weston.ini"
    DISPLAY=":$display" XDG_RUNTIME_DIR="$dir/run" "$weston" --backend=x11 --renderer=pixman \
        --width=$((screen_w - 40)) --height=$((screen_h - 40)) --socket=wayland-mico -c "$dir/weston.ini" \
        --log="$dir/weston.log" >/dev/null 2>&1 &
    echo $! >>"$dir/pids"
    i=0
    until [ -e "$dir/run/wayland-mico" ] || [ $i -ge 50 ]; do sleep 0.1; i=$((i + 1)); done
    echo "unset DISPLAY; export XDG_RUNTIME_DIR=$dir/run WAYLAND_DISPLAY=wayland-mico LIBGL_ALWAYS_SOFTWARE=1"
    ;;
stop)
    if [ -f "$dir/pids" ]; then
        # Reverse order: clients first, then the X server.
        for p in $(tac "$dir/pids"); do kill "$p" 2>/dev/null || true; done
        rm -f "$dir/pids"
    fi
    ;;
*)
    echo "usage: $0 x11|wayland|stop DIR" >&2
    exit 2
    ;;
esac
