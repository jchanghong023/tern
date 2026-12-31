#!/bin/bash
# Build the same self-contained ELF for packaging and the isolated storage test.
set -euo pipefail
base=$(dirname -- "$(realpath -e -- "$0")")
stage=$1
mtime=$2
output=$3
header=65536
unset TAR_OPTIONS GZIP
payload=$(mktemp -- "$output.XXXXXXXX")
trap 'rm -f -- "$payload"' EXIT
tar --sort=name --format=gnu --mtime="@$mtime" --owner=0 --group=0 --numeric-owner \
    --mode='u+rwX,go+rX,go-w,u-s,g-s,o-t' -C "$stage" -cf - . | gzip -n -1 > "$payload"
read -r sha _ < <(sha256sum < "$payload")
"$base/cc" -std=gnu23 -Os -Wall -Wextra -Werror -fPIE -pie -s \
    -DHEADER_BYTES=$header -DPAYLOAD_BYTES="$(stat -c %s -- "$payload")LL" \
    -DPAYLOAD_SHA="\"$sha\"" \
    "$base/launcher.c" -o "$output"
# Keep the compressed bytes outside the ELF's loadable segments.
(( $(stat -c %s -- "$output") <= header )) || { echo 'Tern launcher exceeds header size' >&2; exit 1; }
truncate -s "$header" -- "$output"
cat -- "$payload" >> "$output"
chmod 0755 -- "$output"
