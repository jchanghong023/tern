#!/bin/sh
# Run a command with an existing private XDG runtime directory or a transient one.
if [ "$#" -eq 0 ]; then
    printf 'Usage: %s command [args...]\n' "$0" >&2
    exit 2
fi

# glibc's locale can print the C charmap and exit successfully on a missing
# locale. A diagnostic alongside the charmap is not a successful probe.
# Multiple categories often share one locale. Cache only the last probe,
# including a failed one, for this invocation of ensure_utf8.
probe_locale() {
    if [ "$1" = "$last_locale" ]; then
        [ -n "$charmap" ]
        return
    fi
    last_locale=$1
    charmap=$(/usr/bin/env LC_ALL="$1" /usr/bin/locale charmap 2>&1) || charmap=
    case $charmap in
        ''|*'
'*) charmap=; return 1 ;;
    esac
}

ensure_utf8() {
    last_locale=
    ctype=${LC_ALL:-${LC_CTYPE:-${LANG:-C}}}
    categories='COLLATE NUMERIC TIME MONETARY MESSAGES PAPER NAME ADDRESS
                TELEPHONE MEASUREMENT IDENTIFICATION'
    if [ -n "${LC_ALL-}" ]; then
        if probe_locale "$LC_ALL"; then
            [ "$charmap" = UTF-8 ] && return
            # Keep the effective categories when unmasking LC_CTYPE.
            for category in $categories; do
                export "LC_$category=$LC_ALL"
            done
        fi
        unset LC_ALL
    fi

    # An invalid LANG can still break setlocale(LC_ALL, "") even with a
    # working LC_CTYPE. Prefer valid inherited settings over a new locale.
    if [ -n "${LANG-}" ] && ! probe_locale "$LANG"; then
        unset LANG
    fi
    lang_charmap=${charmap-}
    for category in $categories; do
        eval "value=\${LC_$category-}"
        if [ -n "$value" ] && [ "$value" != "${LANG-}" ] && ! probe_locale "$value"; then
            unset "LC_$category"
        fi
    done
    if [ -n "${LC_CTYPE-}" ]; then
        if probe_locale "$LC_CTYPE"; then
            [ "$charmap" = UTF-8 ] && return
        else
            unset LC_CTYPE
        fi
    fi
    if [ -n "${LANG-}" ] && [ "$lang_charmap" = UTF-8 ]; then
        unset LC_CTYPE
        return
    fi

    # CentOS 7 need not have C.UTF-8 or any particular regional locale.
    case $ctype in
        zh|zh_*|zh.*)
            region=${ctype%%[.@]*}
            set -- "$region.UTF-8" zh_CN.UTF-8 C.utf8 en_US.UTF-8 ;;
        *) set -- C.utf8 en_US.UTF-8 zh_CN.UTF-8 ;;
    esac
    for candidate do
        if probe_locale "$candidate" && [ "$charmap" = UTF-8 ]; then
            export LC_CTYPE="$candidate"
            return
        fi
    done
    available=$(LC_ALL=C /usr/bin/locale -a 2>/dev/null |
        LC_ALL=C /usr/bin/awk 'tolower($0) ~ /\.utf-?8(@|$)/' |
        while IFS= read -r candidate; do
            if probe_locale "$candidate" && [ "$charmap" = UTF-8 ]; then
                printf '%s\n' "$candidate"
                break
            fi
        done)
    if [ -n "$available" ]; then
        export LC_CTYPE="$available"
    fi
}
ensure_utf8

# launch.sh already validated and selected the private directory (including
# the persistent fallback). Do not re-resolve it or switch to a host runtime.
if [ -n "${TERN_CENTOS7_ROOT-}" ]; then
    export XDG_RUNTIME_DIR="${TERN_CENTOS7_RUNTIME:?missing Tern runtime directory}"
    exec "$@"
fi

case ${XDG_RUNTIME_DIR-} in
    /*) runtime=$(/usr/bin/readlink -f -- "$XDG_RUNTIME_DIR") || runtime= ;;
    *) runtime= ;;
esac
case $runtime in
    ''|/tmp|/tmp/*) ;;
    *)
        if [ -d "$runtime" ] && [ -w "$runtime" ] && [ -x "$runtime" ] &&
           [ "$(/usr/bin/stat -c '%u:%a' -- "$runtime")" = "$(/usr/bin/id -u):700" ]; then
            XDG_RUNTIME_DIR=$runtime
            export XDG_RUNTIME_DIR
            exec "$@"
        fi
        ;;
esac

if [ -n "${TERN_CENTOS7_RUNTIME-}" ]; then
    export XDG_RUNTIME_DIR="$TERN_CENTOS7_RUNTIME"
    exec "$@"
fi

runtime=$(umask 077; /usr/bin/mktemp -d /dev/shm/xdg-runtime.XXXXXXXX) || exit 1
trap 'rc=$?; /usr/bin/rmdir -- "$runtime" 2>/dev/null || :; exit "$rc"' EXIT
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM
XDG_RUNTIME_DIR=$runtime
export XDG_RUNTIME_DIR
"$@"
