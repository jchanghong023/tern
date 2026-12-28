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
original=$browser/engine
view=$runtime/engine
cache=$CENTOS7_CACHE/browser-runtime
lock=$base/browser-runtime.lock.tsv
[[ -x $original/ABHost ]] || fail 'stage the official ABKit engine first'

# WebKit and GStreamer look up helpers by their published names. Keep those
# names for launchers and move only the derived ELF names, preserving $ORIGIN.
declare -A helpers=(
    [ABWebProcess]=1
    [ABNetworkProcess]=1
    [lib/gstreamer-1.0/gst-plugin-scanner]=1
)

if (( !verify )); then
    mkdir -p -- "$cache/downloads"
    exec 9>"$cache/.lock"
    flock 9
    work=$(mktemp -d -- "$cache/.prepare.XXXXXXXX")
    trap 'rm -rf -- "$work"' EXIT
    mkdir -- "$runtime"
    mkdir -- "$runtime/lib"
    cp -al -- "$original" "$view"
    for path in "${!helpers[@]}"; do
        mv -T -- "$view/$path" "$view/$path.elf"
    done
else
    [[ -d $runtime && ! -L $runtime && -d $view && ! -L $view ]] ||
        fail 'missing regular runtime or engine directory'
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

links=(
    lib/ld-musl-x86_64.so.1:../engine/ld-musl-x86_64.so.1
    lib/libc.musl-x86_64.so.1:ld-musl-x86_64.so.1
)
declare -A expected=([SOURCES.tsv]=1 [engine]=1 [etc/ld-musl-x86_64.path]=1)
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
copy_local "$base/browser-host.sh" "$browser/ABHost" 0755
# The loader uses the directory above its own directory as its configuration
# prefix. An empty path file stops it from falling back to system libraries.
copy_local /dev/null "$runtime/etc/ld-musl-x86_64.path" 0644
for path in "${!helpers[@]}"; do
    copy_local "$base/browser-runtime-entry.sh" "$view/$path" 0755
    expected[engine/$path]=1
done

if (( verify )); then
    find "$original" -mindepth 1 -printf '%P\0' | {
        while IFS= read -r -d '' path; do
            from=$original/$path
            target=$path
            if [[ ${helpers[$path]:-} ]]; then target=$path.elf; fi
            to=$view/$target
            expected[engine/$target]=1
            if [[ -L $from ]]; then
                [[ -L $to && $(readlink -- "$from") == "$(readlink -- "$to")" ]] ||
                    fail "derived engine symlink differs from original: $path"
            elif [[ -d $from ]]; then
                [[ -d $to && ! -L $to ]] || fail "missing regular derived engine directory: $path"
            else
                check_file "$to" "$(stat -c '%a' -- "$from")"
                [[ $from -ef $to ]] || cmp -s -- "$from" "$to" ||
                    fail "derived engine file differs from original: $path"
            fi
        done
        for path in "${!expected[@]}"; do
            while [[ $path == */* ]]; do
                path=${path%/*}
                [[ -d $runtime/$path && ! -L $runtime/$path ]] ||
                    fail "not a regular runtime directory: $path"
                expected[$path]=1
            done
        done
        find "$runtime" -mindepth 1 -printf '%P\0' |
            while IFS= read -r -d '' path; do
                [[ ${expected[$path]:-} ]] || fail "unexpected runtime member: $path"
            done
    }
fi
