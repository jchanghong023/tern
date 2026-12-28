#!/bin/bash
set -euo pipefail
unset LD_LIBRARY_PATH LD_PRELOAD LD_AUDIT CDPATH

fail() { printf 'Tern browser: %s\n' "$*" >&2; exit 1; }
(( EUID != 0 )) || fail 'the unprivileged browser sandbox must be started as a regular user'
host=$(/usr/bin/readlink -e -- "${BASH_SOURCE[0]}")
browser=${host%/*}
runtime=$browser/runtime
engine=$browser/engine
loader=$runtime/lib/ld-musl-x86_64.so.1
bwrap=$runtime/bin/bwrap
[[ -x $loader && -x $bwrap && -x $engine/ABHost ]] || fail 'the bundled browser runtime is incomplete'

# Tern creates a per-host directory for its wake sockets and shared frame
# files. It passes the original paths over the protocol; preserve them but
# never expose other instances, other IPC endpoints, or the caller's TMPDIR.
ipc_dir=${STENCIL_WEBKIT_IPC_DIR:-}
[[ $ipc_dir == /dev/shm/* ]] || fail 'STENCIL_WEBKIT_IPC_DIR must name a private directory directly under /dev/shm'
case ${ipc_dir#/dev/shm/} in
    ''|.|..|*/*) fail 'STENCIL_WEBKIT_IPC_DIR must name a private directory directly under /dev/shm' ;;
esac
[[ -d $ipc_dir && ! -L $ipc_dir && $(/usr/bin/stat -c '%u:%a' -- "$ipc_dir") == "$EUID:700" ]] ||
    fail "Tern's IPC directory must be owned by this user with mode 0700: $ipc_dir"

ca=$runtime/etc/ssl/certs/ca-certificates.crt
for candidate in "${SSL_CERT_FILE:-}" /etc/pki/tls/certs/ca-bundle.crt /etc/ssl/certs/ca-certificates.crt /etc/ssl/cert.pem; do
    if [[ -f $candidate && -r $candidate ]]; then
        ca=$(/usr/bin/readlink -e -- "$candidate")
        break
    fi
done

# The outer sandbox isolates ABHost and the WebKit network process while
# retaining the network for DNS/HTTP(S). WebKit adds its own inner sandbox.
args=(
    --unshare-user --unshare-pid --unshare-ipc --unshare-uts
    --die-with-parent --new-session --clearenv
    --proc /proc --dev /dev
    --dir /tmp
    # WebKit requires these bind sources in its inner sandbox. Supply empty
    # directories rather than exposing host sysfs to either sandbox.
    --dir /sys/block --dir /sys/bus --dir /sys/class --dir /sys/dev --dir /sys/devices
    --bind "$ipc_dir" "$ipc_dir"
    --ro-bind "$runtime/lib" /lib
    --ro-bind "$runtime/bin" /usr/bin
    --symlink /usr/bin/sh /bin/sh
    --ro-bind "$engine" /opt/abkit
    --ro-bind-try /etc/resolv.conf /etc/resolv.conf
    --ro-bind-try /etc/hosts /etc/hosts
    --ro-bind-try /etc/localtime /etc/localtime
    --ro-bind "$ca" /etc/ssl/certs/ca-certificates.crt
    --symlink certs/ca-certificates.crt /etc/ssl/cert.pem
    --symlink /etc/ssl/certs/ca-certificates.crt /etc/pki/tls/certs/ca-bundle.crt
    # ABKit's Fontconfig scans this directory and its own bundled DejaVu.
    --ro-bind "$runtime/share/fonts" /usr/share/fonts
    --perms 0700 --dir /home/browser
    --perms 0700 --dir /run/abkit
    --perms 0700 --dir /run/abkit/tmp
    --setenv HOME /home/browser
    --setenv PATH /usr/bin
    --setenv XDG_RUNTIME_DIR /run/abkit
    --setenv TMPDIR /run/abkit/tmp
    --setenv SSL_CERT_FILE /etc/ssl/certs/ca-certificates.crt
    --setenv LIBGL_ALWAYS_SOFTWARE 1
    --setenv EGL_PLATFORM surfaceless
    --chdir /opt/abkit
)
for key in LANG LC_ALL http_proxy https_proxy all_proxy no_proxy HTTP_PROXY HTTPS_PROXY ALL_PROXY NO_PROXY; do
    if [[ -v $key ]]; then args+=(--setenv "$key" "${!key}"); fi
done

# Only the ABHost profile (not the surrounding Tern config directory) is
# writable. Use a fixed sandbox path regardless of where the bundle lives.
engine_args=()
profile=
while (( $# )); do
    if [[ $1 == --data-dir ]]; then
        (( $# > 1 )) && [[ -n $2 && -z $profile ]] || fail 'expected one directory after --data-dir'
        (umask 077; /usr/bin/mkdir -p -- "$2") || fail "cannot create browser data directory: $2"
        profile=$(/usr/bin/readlink -e -- "$2")
        [[ $profile != / ]] || fail 'the browser data directory cannot be the filesystem root'
        args+=(--bind "$profile" /var/lib/abkit)
        engine_args+=(--data-dir /var/lib/abkit)
        shift 2
    else
        engine_args+=("$1")
        shift
    fi
done

# Bootstrap without relying on a system musl interpreter. Inside the mount
# namespace every ELF, including kernel-executed WebKit children, uses /lib.
exec "$loader" --library-path "$runtime/lib" "$bwrap" "${args[@]}" -- /usr/bin/abhost-entry ${engine_args[@]+"${engine_args[@]}"}
