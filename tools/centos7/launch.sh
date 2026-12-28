#!/bin/sh
# Quit the existing Tern GUI normally before selecting a different run*.csh
# launcher; a forwarded window launch keeps the running GUI's mode.
set -eu
root=${0%/bin/launch.sh}
case $root in
    *:*) printf 'The Tern bundle path cannot contain a colon.\n' >&2; exit 1 ;;
esac

# Preserve the user's X11 display and authority, but never follow a WSLg
# Unix display or reuse its audio/runtime directories.
unset WAYLAND_DISPLAY WAYLAND_SOCKET WSLG_RUNTIME_DIR WSLG_SYSTEM_DISTRO
unset LD_LIBRARY_PATH LD_PRELOAD LD_AUDIT
wslg_path() {
    [ -n "${1-}" ] || return 1
    case "$(/usr/bin/readlink -f -- "$1")" in /mnt/wslg|/mnt/wslg/*) return 0 ;; esac
    return 1
}
case ${DISPLAY-} in
    :*|unix:*|*/unix:*)
        number=${DISPLAY##*:}
        number=${number%%.*}
        case $number in
            ''|*[!0-9]*) ;;
            *) if wslg_path "/tmp/.X11-unix/X$number"; then unset DISPLAY; fi ;;
        esac
        ;;
esac
if wslg_path "${XAUTHORITY-}"; then unset XAUTHORITY; fi
if wslg_path "${XDG_RUNTIME_DIR-}"; then unset XDG_RUNTIME_DIR; fi
case ${PULSE_SERVER-} in */mnt/wslg/*) unset PULSE_SERVER ;; esac

unset VK_ADD_DRIVER_FILES VK_LOADER_DRIVERS_SELECT VK_LOADER_DRIVERS_DISABLE
unset VK_ADD_LAYER_PATH VK_INSTANCE_LAYERS VK_LOADER_LAYERS_ENABLE VK_LOADER_LAYERS_ALLOW
unset MESA_LOADER_DRIVER_OVERRIDE GALLIUM_DRIVER
export STENCIL_DISPLAY_SERVER=x11 STENCIL_GPU_API=vulkan STENCIL_GPU=cpu
export VK_DRIVER_FILES="$root/icd/lvp_icd.json" VK_ICD_FILENAMES="$root/icd/lvp_icd.json"
export VK_LAYER_PATH="$root/layers" VK_IMPLICIT_LAYER_PATH="$root/layers" VK_LOADER_LAYERS_DISABLE='*'
export XKB_CONFIG_ROOT="$root/share/X11/xkb" XLOCALEDIR="$root/share/X11/locale"
export XDG_DATA_DIRS="$root/share:${XDG_DATA_DIRS:-/usr/local/share:/usr/share}"
export SHELL=/bin/tcsh

# Only the separate ABHost process can load the bundled musl WebKit.
export STENCIL_WEBKIT=agent STENCIL_WEBKIT_REQUIRE_AGENT=1
export STENCIL_WEBKIT_DIR="$root/browser"

# A transient XDG_RUNTIME_DIR is per invocation. Give the daemon and later CLI
# calls a stable socket while still honoring an explicitly isolated instance.
export TERN_DAEMON_SOCKET="${TERN_DAEMON_SOCKET:-${TERN_CONFIG_DIR:-${XDG_CONFIG_HOME:-$HOME/.config}/Tern}/daemon.sock}"

# main.rs consumes its own detach marker before opening a window. Tern has no
# --foreground flag; suppress its automatic detach so the runtime wrapper
# waits until the foreground window exits.
exec "$root/bin/with-xdg-runtime.sh" /usr/bin/env TERN_DETACHED=1 "$root/bin/tern" "$@"
