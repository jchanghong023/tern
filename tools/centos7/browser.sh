#!/bin/bash
set -euo pipefail
export LC_ALL=C
unset CDPATH TAR_OPTIONS GZIP
umask 022

fail() { printf 'browser.sh: %s\n' "$*" >&2; exit 1; }
(( $# == 1 )) || fail 'usage: bash browser.sh <bundle> | --verify-archive'
here=$(dirname -- "$(realpath -e -- "$0")")
cache=${CENTOS7_CACHE:-/root/centos7-compat/tern-cache}
[[ $cache == /* ]] || fail 'CENTOS7_CACHE must be an absolute path'
readonly version=0.2.11 target=linux-musl-x86_64
readonly source=stencil-hq/abkit@a34e843e43b5137c11ef20ebd4a29be2ab9f0ae0
readonly build=20261228-024435-a34e843 name=abkit-$version-linux-musl-x64.tar.gz
readonly url=https://dl.stencil.so/builds/abkit/$build/$name
readonly manifest=$here/browser-abkit-manifest.txt signature=$here/browser-abkit-manifest.sig.b64
# Stencil's Cloud KMS RSA-3072 release key, pinned by the official ABKit installer.
readonly key=$here/browser-abkit-release.pem

openssl dgst -sha256 -verify "$key" -signature <(base64 --decode -- "$signature") \
    <(printf 'stencil.build-manifest.v1\n'; cat -- "$manifest") >&2 ||
    fail 'ABKit manifest signature is invalid'

# Bind the verified manifest to this exact release, and reject ambiguous records.
entry=$(awk -v version="$version" -v source="$source" -v target="$target" -v name="$name" '
    $1 == "product" { products++; product = $0 }
    $1 == "version" { versions++; release = $0 }
    $1 == "channel" { channels++; channel = $0 }
    $1 == "source" { sources++; origin = $0 }
    $1 == "file" && ($4 == target || $5 == name) { files++; if (NF == 5 && $4 == target && $5 == name) entry = $2 " " $3 }
    END {
        if (products != 1 || product != "product abkit" || versions != 1 || release != "version " version ||
            channels != 1 || channel != "channel stable" || sources != 1 || origin != "source " source ||
            files != 1 || entry == "") exit 1
        print entry
    }
' "$manifest") || fail 'signed manifest does not name the pinned stable ABKit build and target'
read -r hash size <<< "$entry"
[[ $hash =~ ^[0-9a-f]{64}$ && $size =~ ^[1-9][0-9]{0,15}$ ]] || fail 'invalid signed archive hash or size'

verify_digest() {
    local file=$1 digest=$2
    [[ -f $file && ! -L $file ]] || fail "not a regular file: $file"
    [[ $(sha256sum < "$file") == "$digest  -" ]] || fail "SHA-256 mismatch: $file"
}

verify_archive() {
    local archive=$1
    [[ -f $archive && ! -L $archive ]] || fail "ABKit archive is not a regular file: $archive"
    [[ $(stat -c %s -- "$archive") == "$size" ]] || fail "ABKit archive length mismatch: $archive"
    verify_digest "$archive" "$hash"
}

download() {
    curl --disable --fail --location --proto '=https' --proto-redir '=https' --silent --show-error \
        --connect-timeout 15 --max-time 300 "$@"
}

if [[ $1 == --verify-archive ]]; then
    cache=$(realpath -e -- "$cache")
    exec {cache_lock}<"$cache"
    flock -s "$cache_lock"
    verify_archive "$cache/$name"
    printf '%s\n' "$cache/$name"
    exit
fi

bundle=$(realpath -e -- "$1")
mkdir -p -- "$cache"
cache=$(realpath -e -- "$cache")
archive=$cache/$name
exec {cache_lock}<"$cache"
flock "$cache_lock"
work=$(mktemp -d "$cache/.abkit-$version.XXXXXXXX")
trap 'rm -rf -- "$work"' EXIT
if [[ ! -e $archive && ! -L $archive ]]; then
    download --max-filesize "$size" --output "$work/engine.tar.gz" "$url"
    verify_archive "$work/engine.tar.gz"
    mv -- "$work/engine.tar.gz" "$archive"
else
    verify_archive "$archive"
fi

engine=$bundle/browser/engine
provenance=$bundle/provenance/abkit
notices=$bundle/licenses/abkit
notice_cache=$cache/abkit-$version-licenses
notice_lock=$here/browser-abkit-notices.lock.tsv
mkdir -p -- "$bundle/browser" "$provenance" "$notices" "$notice_cache"
{
    IFS= read -r _
    while IFS=$'\t' read -r file digest notice_url archive_digest member; do
        if [[ ! -e $notice_cache/$file && ! -L $notice_cache/$file ]]; then
            if [[ -n $member ]]; then
                download --output "$work/source.tar.xz" "$notice_url"
                verify_digest "$work/source.tar.xz" "$archive_digest"
                tar --extract --xz --to-stdout --file "$work/source.tar.xz" -- "$member" > "$work/notice"
            else
                download --output "$work/notice" "$notice_url"
            fi
            verify_digest "$work/notice" "$digest"
            mv -- "$work/notice" "$notice_cache/$file"
        else
            verify_digest "$notice_cache/$file" "$digest"
        fi
        install -m 0644 -- "$notice_cache/$file" "$notices/$file"
    done
} < "$notice_lock"
install -m 0644 -- "$notice_lock" "$provenance/notices.lock.tsv"
cat > "$notices/LICENSE-SCOPE.txt" <<EOF
ABKit $version ($target), $source
Private local verification only. Do not publish or redistribute this bundle.

The unmodified contents of the Stencil-signed binary archive are in browser/engine.
That archive did not include a license manifest or software bill of materials. The notices
here come from the pinned ABKit source and known dependency source versions,
listed with their hashes in provenance/abkit/notices.lock.tsv. They are not a
complete inventory or a corresponding-source offer. In particular, the upstream
build used Alpine 3.22 without a pinned list of binary package revisions, so the
precise transitive dependency sources and licenses have not been established.
EOF
mkdir -- "$engine"
# The pinned and signed tar contains one abkit/ directory. Preserve all files
# as published, including the executables, plugins, resources and private libs.
tar --extract --gzip --file "$archive" --directory "$engine" --strip-components=1 \
    --no-same-owner --no-same-permissions
install -m 0644 -- "$manifest" "$provenance/abkit-build-manifest.txt"
base64 --decode -- "$signature" > "$provenance/abkit-build-manifest.txt.sig"
install -m 0644 -- "$key" "$provenance/stencil-release.pem"
printf 'url\tfile\tsha256\tbytes\n%s\t%s\t%s\t%s\n' "$url" "$name" "$hash" "$size" > "$provenance/archive.tsv"
