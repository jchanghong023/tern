#!/bin/bash -p
set -euo pipefail
unset LD_LIBRARY_PATH LD_PRELOAD LD_AUDIT CDPATH

fail() { printf 'Tern browser: %s\n' "$*" >&2; exit 1; }
(( EUID != 0 )) || fail 'the browser must be started as a regular user'
host=$(/usr/bin/readlink -e -- "${BASH_SOURCE[0]}")
browser=${host%/*}
[[ $browser != *:* && $browser != *$'\n'* ]] || fail 'the browser bundle path cannot contain a colon or newline'
runtime=$browser/runtime
engine=$runtime/engine
loader=$engine/ld-musl-x86_64.so.1
[[ -x $loader && -x $engine/ABHost && -f $runtime/etc/ld-musl-x86_64.path ]] || fail 'the bundled browser runtime is incomplete'

ca=$runtime/etc/ssl/certs/ca-certificates.crt
for candidate in "${SSL_CERT_FILE:-}" /etc/pki/tls/certs/ca-bundle.crt /etc/ssl/certs/ca-certificates.crt /etc/ssl/cert.pem; do
    if [[ -f $candidate && -r $candidate ]]; then
        ca=$(/usr/bin/readlink -e -- "$candidate")
        break
    fi
done

# The CentOS build can run where user namespaces are unavailable. The upstream
# WebKit setting applies only to this browser process tree, never to Tern.
child_env=(
    PATH=/usr/bin:/bin
    WEBKIT_DISABLE_SANDBOX_THIS_IS_DANGEROUS=1
    "SSL_CERT_FILE=$ca"
    "FONTCONFIG_FILE=$engine/lib/fonts/fonts.conf"
    "FONTCONFIG_PATH=$engine/lib/fonts"
    "GST_PLUGIN_SYSTEM_PATH_1_0=$engine/lib/gstreamer-1.0"
    "GST_PLUGIN_SCANNER_1_0=$engine/lib/gstreamer-1.0/gst-plugin-scanner"
    LIBGL_ALWAYS_SOFTWARE=1
    EGL_PLATFORM=surfaceless
)
# WebKit's network and web processes and the plugin scanner inherit this
# environment. Keep the real HOME, but redirect GLib and media storage.
if [[ -n ${TERN_CENTOS7_ROOT:-} ]]; then
    umask 077
    for key in XDG_CONFIG_HOME XDG_DATA_HOME XDG_STATE_HOME XDG_CACHE_HOME TMPDIR; do
        [[ ${!key:-} == /* ]] || fail "expected an absolute $key"
        child_env+=("$key=${!key}")
    done
    if [[ -n ${STENCIL_WEBKIT_IPC_DIR:-} ]]; then
        child_env+=("STENCIL_WEBKIT_IPC_DIR=$STENCIL_WEBKIT_IPC_DIR")
    fi
fi
for key in HOME LANG LC_ALL XDG_RUNTIME_DIR http_proxy https_proxy all_proxy no_proxy HTTP_PROXY HTTPS_PROXY ALL_PROXY NO_PROXY; do
    if [[ -v $key ]]; then child_env+=("$key=${!key}"); fi
done

# Keep profile data private and resolve relative paths before changing cwd.
engine_args=()
profile=
while (( $# )); do
    if [[ $1 == --data-dir ]]; then
        (( $# > 1 )) && [[ -n $2 && -z $profile ]] || fail 'expected one directory after --data-dir'
        (umask 077; /usr/bin/mkdir -p -- "$2") || fail "cannot create browser data directory: $2"
        profile=$(/usr/bin/readlink -e -- "$2")
        [[ $profile != / ]] || fail 'the browser data directory cannot be the filesystem root'
        engine_args+=(--data-dir "$profile")
        shift 2
    else
        engine_args+=("$1")
        shift
    fi
done

# The explicit interpreter lives alongside ABHost, so /proc/self/exe-based
# discovery also finds the derived engine directory. No system musl is used.
cd -- "$engine"
exec /usr/bin/env -i "${child_env[@]}" "$loader" --library-path "$runtime/lib" -- "$engine/ABHost" ${engine_args[@]+"${engine_args[@]}"}
