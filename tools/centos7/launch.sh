#!/bin/sh
# Embedded in the ELF. Descriptor 3 points at its compressed runtime.
set -eu
payload_sha=$1
shift
launcher=$(/usr/bin/readlink -n /proc/self/fd/3 && printf .)
launcher=${launcher%.}
# Linux appends one marker to an unlinked dentry. A real name can end
# that way too. If replacement raced the inode check, reread before stripping.
case $launcher in
    *' (deleted)')
        if ! [ "$launcher" -ef /proc/self/fd/3 ]; then
            launcher=$(/usr/bin/readlink /proc/self/fd/3)
            launcher=${launcher%' (deleted)'}
        fi ;;
esac
unset TERN_CENTOS7_ALT_SOCKET

# The terminal restores these before launching the user's shell. Only fixed
# variable names enter eval; environment values expand in assignment context.
for name in WAYLAND_DISPLAY WAYLAND_SOCKET WSLG_RUNTIME_DIR WSLG_SYSTEM_DISTRO \
    LD_LIBRARY_PATH LD_PRELOAD LD_AUDIT DISPLAY XAUTHORITY PULSE_SERVER \
    VK_ADD_DRIVER_FILES VK_LOADER_DRIVERS_SELECT VK_LOADER_DRIVERS_DISABLE \
    VK_ADD_LAYER_PATH VK_INSTANCE_LAYERS VK_LOADER_LAYERS_ENABLE VK_LOADER_LAYERS_ALLOW \
    MESA_LOADER_DRIVER_OVERRIDE GALLIUM_DRIVER STENCIL_DISPLAY_SERVER STENCIL_GPU_API \
    STENCIL_GPU VK_DRIVER_FILES VK_ICD_FILENAMES VK_LAYER_PATH VK_IMPLICIT_LAYER_PATH \
    VK_LOADER_LAYERS_DISABLE XKB_CONFIG_ROOT XLOCALEDIR XDG_DATA_DIRS SHELL \
    STENCIL_WEBKIT STENCIL_WEBKIT_REQUIRE_AGENT STENCIL_WEBKIT_DIR \
    TERN_CENTOS7_ROOT TERN_CENTOS7_RUNTIME TERN_DAEMON_SOCKET TERN_DETACHED \
    TERN_CONFIG_DIR XDG_CONFIG_HOME XDG_STATE_HOME XDG_DATA_HOME XDG_CACHE_HOME \
    XDG_RUNTIME_DIR TMPDIR STENCIL_LOG_DIR TERN_LOG_DIR STENCIL_ERROR_LOG_DIR \
    TERN_ERROR_LOG_DIR STENCIL_WEBKIT_DATA_DIR; do
    backup=TERN_CENTOS7_ORIG_$name
    if eval "test \"\${$name+x}\" = x"; then
        eval "$backup=\${$name}"
        export "$backup"
    else
        unset "$backup"
    fi
done
unset TERN_CENTOS7_ROOT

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
if [ "${OMP_CONFIG_ROOT+x}" != x ] && wslg_path "${XDG_RUNTIME_DIR-}"; then unset XDG_RUNTIME_DIR; fi
case ${PULSE_SERVER-} in */mnt/wslg/*) unset PULSE_SERVER ;; esac

# Shared homes can span hosts, and cloned machines can share a machine-id.
# Never claim the old shared daemon.sock or move its snapshots automatically.
host=$(/usr/bin/uname -n)
machine=
if [ -r /etc/machine-id ]; then machine=$(/usr/bin/cat /etc/machine-id); fi
uid=$(/usr/bin/id -u)

unsafe_storage() {
    printf 'Unsafe or inaccessible Tern storage directory for OMP_CONFIG_ROOT: %s\n' "$1" >&2
    exit 1
}

# Batch one level at a time under already validated parents. stat without
# -L rejects symlinks. Leave private_path set for error reporting.
private_dirs() {
    if ! rows=$(LC_ALL=C /usr/bin/stat --printf='%u:%a:%F;' -- "$@" 2>/dev/null); then
        # First launch: create missing siblings together. Never use partial
        # stat output: a missing sibling would shift the following rows.
        if [ -z "$rows" ]; then
            /usr/bin/mkdir -m 700 -- "$@" 2>/dev/null || :
        else
            for private_path do
                private_dirs "$private_path" || return 1
            done
            return 0
        fi
    fi
    for private_path do
        if [ -n "$rows" ]; then
            metadata=${rows%%;*}
            rows=${rows#*;}
        else
            # Check what was created, including when a concurrent launcher won.
            metadata=$(LC_ALL=C /usr/bin/stat -c '%u:%a:%F' -- "$private_path") || return 1
        fi
        # A setgid parent passes its group and setgid bit to new directories.
        case $metadata in
            "$uid":700:directory|"$uid":2700:directory) ;;
            *) return 1 ;;
        esac
        [ -w "$private_path" ] && [ -x "$private_path" ] || return 1
    done
}

if [ "${OMP_CONFIG_ROOT+x}" = x ]; then
    case $OMP_CONFIG_ROOT in
        /*) ;;
        *) unsafe_storage "$OMP_CONFIG_ROOT" ;;
    esac
    home= # Empty when HOME is unset; otherwise include the directory boundary.
    if [ -n "${HOME-}" ]; then
        home=$(/usr/bin/readlink -mn -- "$HOME" && printf .) || unsafe_storage "$HOME"
        home=${home%.}
        home=${home%/}/
    fi
    check_persistent_root() {
        for forbidden in /dev/shm/ "$home"; do
            [ -n "$forbidden" ] || continue
            case "$1/" in
                "$forbidden"*)
                    printf 'OMP_CONFIG_ROOT must be outside %s: %s\n' "$forbidden" "$1" >&2
                    exit 1 ;;
            esac
        done
    }
    check_persistent_root "$OMP_CONFIG_ROOT"
    case $OMP_CONFIG_ROOT/ in
        */../*|/tmp/*|/local/*|*'
'*) unsafe_storage "$OMP_CONFIG_ROOT" ;;
    esac
    # Keep trailing newlines in symlink targets visible to the path check.
    omp=$(/usr/bin/readlink -mn -- "$OMP_CONFIG_ROOT" && printf .) || unsafe_storage "$OMP_CONFIG_ROOT"
    omp=${omp%.}
    check_persistent_root "$omp"
    case $omp in
        /|/tmp|/tmp/*|/local|/local/*|*'
'*) unsafe_storage "$omp" ;;
    esac
    # Existing OMP directories may be readable by others. Never chmod them.
    metadata=$(LC_ALL=C /usr/bin/stat -c '%u:%a:%F' -- "$omp" 2>/dev/null) || {
        (umask 077; /usr/bin/mkdir -p -- "$omp") || unsafe_storage "$omp"
        metadata=$(LC_ALL=C /usr/bin/stat -c '%u:%a:%F' -- "$omp") || unsafe_storage "$omp"
    }
    case $metadata in
        "$uid":7[0145][0145]:directory|"$uid":27[0145][0145]:directory) ;;
        *) unsafe_storage "$omp" ;;
    esac
    [ -w "$omp" ] && [ -x "$omp" ] || unsafe_storage "$omp"
    storage=$omp/tern
    private_dirs "$storage" || unsafe_storage "$storage"
    profile=$storage/config
    state=$storage/state
    cache=$storage/bundles
else
    profile=${TERN_CONFIG_DIR:-${XDG_CONFIG_HOME:-$HOME/.config}/tern}
    state=${TERN_CONFIG_DIR:-${XDG_STATE_HOME:-$HOME/.local/state}/tern}
    cache=${XDG_CACHE_HOME:-$HOME/.cache}/tern-centos7
fi

case $cache in
    *:*|*'
'*) printf 'Invalid Tern runtime cache path: %s\n' "$cache" >&2; exit 1 ;;
    /*) ;;
    *) printf 'Tern needs an absolute cache path: %s\n' "$cache" >&2; exit 1 ;;
esac
if [ "${OMP_CONFIG_ROOT+x}" != x ] && [ ! -d "${cache%/*}" ]; then
    (umask 077; /usr/bin/mkdir -p -- "${cache%/*}")
fi
if ! private_dirs "$cache"; then
    printf 'Unsafe or inaccessible Tern runtime cache: %s\n' "$cache" >&2
    exit 1
fi

# Never overwrite files a running window, daemon or another NFS host may
# still need. A directory becomes visible only after a complete extraction.
root=$cache/$payload_sha
if [ ! -d "$root" ]; then
    (
        umask 077
        export PATH=/usr/bin:/bin
        unset TAR_OPTIONS GZIP
        exec 9>>"$cache/.lock"
        /usr/bin/flock -x 9
        [ ! -d "$root" ] || exit 0
        tmp=$(/usr/bin/mktemp -d -- "$cache/.install.XXXXXXXX")
        trap '/usr/bin/rm -rf -- "$tmp"' EXIT
        trap 'exit 1' HUP INT TERM
        # Hash exactly the stream tar receives, even during an in-place copy.
        # A FIFO keeps the compressed payload off disk on small NFS quotas.
        /usr/bin/mkdir -- "$tmp/tree"
        /usr/bin/mkfifo -- "$tmp/hash"
        /usr/bin/sha256sum < "$tmp/hash" > "$tmp/digest" &
        hash_pid=$!
        /usr/bin/tee "$tmp/hash" <&3 |
            /usr/bin/tar --no-same-owner --no-same-permissions -xzf - -C "$tmp/tree"
        wait "$hash_pid"
        read -r actual _ < "$tmp/digest"
        if [ "$actual" != "$payload_sha" ]; then
            printf 'Tern executable is damaged; copy the entire file again.\n' >&2
            exit 1
        fi
        /usr/bin/mv -T -- "$tmp/tree" "$root"
    )
fi
exec 3<&-
if [ -L "$root" ] || [ ! -x "$root/bin/tern" ]; then
    printf 'Cannot execute Tern from its private runtime cache: %s\n' "$root" >&2
    exit 1
fi

# Give shells a stable command without putting an arbitrary download directory
# first on PATH. A restart can exec the prepared binary directly: passing the
# daemon's open PTYs and sockets through a shell would clobber descriptors.
install_id=$(printf '%s' "$launcher" | /usr/bin/sha256sum)
bin=$cache/.bin-${install_id%% *}
private_dirs "$bin" || unsafe_storage "$bin"
if [ ! -L "$bin/tern" ]; then
    /usr/bin/ln -s -- "$launcher" "$bin/tern" 2>/dev/null || [ -L "$bin/tern" ]
fi
export TERN_CENTOS7_BIN="$bin"

unset VK_ADD_DRIVER_FILES VK_LOADER_DRIVERS_SELECT VK_LOADER_DRIVERS_DISABLE
unset VK_ADD_LAYER_PATH VK_INSTANCE_LAYERS VK_LOADER_LAYERS_ENABLE VK_LOADER_LAYERS_ALLOW
unset MESA_LOADER_DRIVER_OVERRIDE GALLIUM_DRIVER
export STENCIL_DISPLAY_SERVER=x11 STENCIL_GPU_API=vulkan STENCIL_GPU=cpu
# The inner executable pins driver, keyboard and browser paths to its own
# runtime on every start, including a daemon handoff and window relaunch.
export VK_LOADER_LAYERS_DISABLE='*'
export TERN_CENTOS7_DATA_DIRS="${XDG_DATA_DIRS:-/usr/local/share:/usr/share}"
export SHELL=/bin/tcsh

# Only the separate ABHost process can load the bundled musl WebKit.
export STENCIL_WEBKIT=agent STENCIL_WEBKIT_REQUIRE_AGENT=1

digest=$(printf '%s\0' "$host" "$machine" "$profile" "$state" | /usr/bin/sha256sum)
key=$(printf '%.24s' "$digest")

prepare_fast() {
    private_dirs "$1" || return 1
    private_dirs "$1/run" "$1/cache" "$1/tmp" "$1/logs" || return 1
    private_dirs "$1/run/$key" "$1/cache/$key" "$1/tmp/$key" "$1/logs/$key" || return 1
    # A full tmpfs can still create empty files. Force a data page allocation.
    probe=$(/usr/bin/mktemp -- "$1/tmp/$key/.probe.XXXXXXXX" 2>/dev/null) || return 1
    # Some printf implementations report success even when flushing fails.
    if ! /usr/bin/printf x 2>/dev/null >"$probe" || [ ! -s "$probe" ]; then
        /usr/bin/rm -f -- "$probe"
        return 1
    fi
    /usr/bin/rm -f -- "$probe"
}

if [ "${OMP_CONFIG_ROOT+x}" = x ]; then
    private_dirs "$profile" "$state" "$storage/data" "$storage/hosts" "$storage/browser" "$storage/logs" ||
        unsafe_storage "$private_path"
    private_dirs "$storage/hosts/$key" "$storage/browser/$key" "$storage/logs/$key" ||
        unsafe_storage "$private_path"
    fast=/dev/shm/tern-$uid
    if [ "$(LC_ALL=C /usr/bin/stat -c '%u:%a:%F' /dev/shm 2>/dev/null)" != '0:1777:directory' ] ||
       ! prepare_fast "$fast"; then
        fast=$storage/hosts/$key/volatile
        prepare_fast "$fast" || unsafe_storage "$fast"
    fi
    runtime=$fast/run/$key
    # The daemon can still own its original socket if tmpfs filled or
    # recovered. Keep using that socket while caches use the writable tree.
    unset TERN_DAEMON_SOCKET
    if [ "${1-}" = restart ]; then
        case $fast in
            /dev/shm/*) other=$storage/hosts/$key/volatile/run/$key ;;
            *) other=/dev/shm/tern-$uid/run/$key ;;
        esac
        if [ -S "$other/daemon.sock" ] &&
           [ "$(/usr/bin/stat -c %u:%a -- "$other/daemon.sock")" = "$uid:600" ]; then
            export TERN_CENTOS7_ALT_SOCKET="$other/daemon.sock"
        fi
    fi
    export TERN_CENTOS7_ROOT="$storage" TERN_CONFIG_DIR="$profile"
    export XDG_CONFIG_HOME="$profile" XDG_STATE_HOME="$state" XDG_DATA_HOME="$storage/data"
    export XDG_CACHE_HOME="$fast/cache/$key" XDG_RUNTIME_DIR="$runtime" TMPDIR="$fast/tmp/$key"
    export STENCIL_LOG_DIR="$fast/logs/$key" TERN_LOG_DIR="$fast/logs/$key"
    export STENCIL_ERROR_LOG_DIR="$storage/logs/$key" TERN_ERROR_LOG_DIR="$storage/logs/$key"
    export STENCIL_WEBKIT_DATA_DIR="$storage/browser/$key"
else
    # An existing pane's socket takes precedence over the login shell's
    # profile (startup files may change HOME or XDG_CONFIG_HOME). Publish
    # the restart in that same private directory, validated below.
    if [ "${1-}" = restart ] && [ -z "${TERN_DAEMON_SOCKET-}" ]; then
        case ${TERN_PANE_SOCKET-} in
            /dev/shm/tern-"$uid"-*/daemon.sock)
                pane=${TERN_PANE_SOCKET%/daemon.sock}
                pane_key=${pane#/dev/shm/tern-"$uid"-}
                case $pane_key in
                    ''|*[!0-9a-f]*) ;;
                    *) key=$pane_key ;;
                esac ;;
        esac
    fi
    runtime=/dev/shm/tern-$uid-$key
    # /dev/shm is local and sticky. Never follow, repair or remove a directory
    # planted by somebody else. Concurrent launches may race to create it.
    if ! /usr/bin/mkdir -m 700 -- "$runtime" 2>/dev/null && ! [ -d "$runtime" ]; then
        printf 'Cannot create Tern runtime directory: %s\n' "$runtime" >&2
        exit 1
    fi
    if [ -L "$runtime" ] || [ "$(/usr/bin/stat -c '%u:%a' -- "$runtime")" != "$uid:700" ]; then
        printf 'Unsafe Tern runtime directory: %s\n' "$runtime" >&2
        exit 1
    fi
fi
export TERN_CENTOS7_RUNTIME="$runtime"

# Keep the original foreground launch behavior. Restarts exec the inner
# program directly and use Tern's own window restoration markers.
exec "$root/bin/with-xdg-runtime.sh" /usr/bin/env TERN_DETACHED=1 "$root/bin/tern" "$@"
