#!/bin/sh
# Run a command with an existing private XDG runtime directory or a transient one.
if [ "$#" -eq 0 ]; then
    printf 'Usage: %s command [args...]\n' "$0" >&2
    exit 2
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

runtime=$(umask 077; /usr/bin/mktemp -d /dev/shm/xdg-runtime.XXXXXXXX) || exit 1
trap 'rc=$?; /usr/bin/rmdir -- "$runtime" 2>/dev/null || :; exit "$rc"' EXIT
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM
XDG_RUNTIME_DIR=$runtime
export XDG_RUNTIME_DIR
"$@"
