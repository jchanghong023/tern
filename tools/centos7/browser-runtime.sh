#!/bin/bash
set -euo pipefail
export LC_ALL=C
unset CDPATH TAR_OPTIONS GZIP BZIP BZIP2 XZ_OPT
umask 022

fail() { printf 'browser-runtime.sh: %s\n' "$*" >&2; exit 1; }
verify=0
if [[ ${1:-} == --verify-stage ]]; then verify=1; shift; fi
(( $# == 1 )) || fail 'usage: browser-runtime.sh [--verify-stage] BUNDLE_ROOT'
[[ ${CENTOS7_CACHE:-} == /* ]] || fail 'CENTOS7_CACHE must be an absolute path'
base=$(dirname -- "$(realpath -e -- "${BASH_SOURCE[0]}")")
bundle=$(realpath -e -- "$1")
browser=$bundle/browser
runtime=$browser/runtime
cache=$CENTOS7_CACHE/browser-runtime
lock=$base/browser-runtime.lock.tsv
[[ -x $browser/engine/ABHost ]] || fail 'stage the official ABKit engine first'

if (( !verify )); then
    mkdir -p -- "$cache/downloads"
    exec 9>"$cache/.lock"
    flock 9
    work=$(mktemp -d -- "$cache/.prepare.XXXXXXXX")
    trap 'rm -rf -- "$work"' EXIT
    mkdir -- "$runtime"
fi

check_hash() { printf '%s  %s\n' "$2" "$1" | sha256sum --check --status; }
check_file() {
    [[ -f $1 && ! -L $1 && $(stat -c '%a' -- "$1") == "${2#0}" ]] || fail "missing regular file or wrong mode: $1"
}

copy_local() {
    local source=$1 output=$2 mode=$3
    if (( verify )); then
        check_file "$output" "$mode"
        cmp -s -- "$source" "$output" || fail "staged file differs from source: $output"
    else
        install -Dm "$mode" -- "$source" "$output"
    fi
}

links=(lib/libc.musl-x86_64.so.1:ld-musl-x86_64.so.1 lib/libcap.so.2:libcap.so.2.78 bin/sh:busybox bin/true:busybox)
declare -A expected=([SOURCES.tsv]=1 [bin/abhost-entry]=1)
while IFS=$'\t' read -r url sha member output mode _; do
    case $url in ''|\#*) continue ;; esac
    expected[$output]=1
    archive=$cache/downloads/${url##*/}
    if [[ ! -f $archive ]]; then
        (( !verify )) || fail "missing cached input: $archive"
        curl --fail --silent --show-error --location --proto '=https' --proto-redir '=https' --output "$work/download" "$url"
        check_hash "$work/download" "$sha" || fail "SHA-256 mismatch for $url"
        mv -- "$work/download" "$archive"
    else
        check_hash "$archive" "$sha" || fail "SHA-256 mismatch for cached input: $archive"
    fi
    if [[ $member == - ]]; then
        copy_local "$archive" "$runtime/$output" "$mode"
    elif (( verify )); then
        check_file "$runtime/$output" "$mode"
        # Compare streamed bytes without dropping tar errors on broken archives.
        input_hash=$(tar --ignore-zeros --warning=no-unknown-keyword -xOf "$archive" -- "$member" | sha256sum)
        output_hash=$(sha256sum < "$runtime/$output")
        [[ $input_hash == "$output_hash" ]] || fail "staged file differs from locked input: $output"
    else
        tar --ignore-zeros --warning=no-unknown-keyword -xOf "$archive" -- "$member" > "$work/member"
        install -Dm "$mode" -- "$work/member" "$runtime/$output"
    fi
done < "$lock"

for link in "${links[@]}"; do
    path=${link%:*}
    target=${link#*:}
    expected[$path]=1
    if (( verify )); then
        [[ -L $runtime/$path && $(readlink -- "$runtime/$path") == "$target" ]] || fail "unexpected runtime symlink: $path"
    else
        ln -s -- "$target" "$runtime/$path"
    fi
done

copy_local "$lock" "$runtime/SOURCES.tsv" 0644
copy_local "$base/browser-runtime-entry.sh" "$runtime/bin/abhost-entry" 0755
copy_local "$base/browser-host.sh" "$browser/ABHost" 0755

if (( verify )); then
    [[ -d $runtime && ! -L $runtime ]] || fail "not a regular runtime directory: $runtime"
    for path in "${!expected[@]}"; do
        while [[ $path == */* ]]; do
            path=${path%/*}
            [[ -d $runtime/$path && ! -L $runtime/$path ]] || fail "not a regular runtime directory: $path"
        done
    done
    find "$runtime" -mindepth 1 ! -type d -printf '%P\0' |
        while IFS= read -r -d '' path; do
            [[ ${expected[$path]:-} ]] || fail "unexpected runtime member: $path"
        done
fi
