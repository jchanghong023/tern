#!/bin/sh
# Mirror the pinned WebKit's real namespace probe in this mount namespace.
# WebKit also probes itself, but does not report its probe error to the caller.
if ! /usr/bin/bwrap --ro-bind / / --proc /proc --dev /dev --unshare-all true; then
    printf 'Tern browser: the nested WebKit sandbox is unavailable; refusing to start ABHost.\n' >&2
    exit 1
fi
exec /opt/abkit/ABHost "$@"
