#!/bin/bash -p
set -euo pipefail
unset LD_LIBRARY_PATH LD_PRELOAD LD_AUDIT CDPATH

helper=$(/usr/bin/readlink -e -- "${BASH_SOURCE[0]}")
engine=${helper%/*}
# The plugin scanner is under engine/lib/gstreamer-1.0; WebKit helpers
# are siblings of the loader. Each ELF keeps its original $ORIGIN.
if [[ ${helper##*/} == gst-plugin-scanner ]]; then
    engine=${engine%/lib/gstreamer-1.0}
fi
exec "$engine/ld-musl-x86_64.so.1" --library-path "${engine%/*}/lib" -- "$helper.elf" "$@"
