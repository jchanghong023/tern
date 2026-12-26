#!/usr/bin/env bash
set -euo pipefail

case ${CENTOS7_CACHE:-} in
    /*) ;;
    *) printf 'driver.sh: set CENTOS7_CACHE to an absolute path\n' >&2; exit 1 ;;
esac

script=${BASH_SOURCE[0]}
lock=$(dirname -- "$script")/driver.lock.tsv
cache=$CENTOS7_CACHE/driver
prefix=$cache/prefix
icd=share/vulkan/icd.d/lvp_icd.x86_64.json
mkdir -p -- "$cache"
exec 9>"$cache/.lock"
flock 9

fingerprint=$(cat -- "$script" "$lock" | sha256sum)
stamp=$prefix/share/provenance/.driver-inputs
if [[ -f $stamp && $(<"$stamp") == "$fingerprint" ]]; then
    printf '%s\n' "$prefix"
    exit 0
fi

work=$(mktemp -d -- "$cache/.prepare.XXXXXX")
trap 'rm -rf -- "$work"' EXIT
stage=$work/prefix
mkdir -p -- "$cache/downloads" "$stage/lib" "$stage/${icd%/*}" "$stage/share/provenance"

# Cache by content so shared notices are only downloaded once.
fetch() {
    local url=$1 sha=$2
    downloaded=$cache/downloads/$sha
    if [[ ! -f $downloaded ]] || ! printf '%s  %s\n' "$sha" "$downloaded" | sha256sum --check --status; then
        curl --fail --silent --show-error --location "$url" --output "$work/download"
        printf '%s  %s\n' "$sha" "$work/download" | sha256sum --check --status || {
            printf 'driver.sh: SHA-256 mismatch for %s\n' "$url" >&2
            return 1
        }
        mv -fT -- "$work/download" "$downloaded"
    fi
}

while IFS=$'\t' read -r kind package url sha license libraries; do
    case $kind in ''|\#*) continue ;; esac
    fetch "$url" "$sha"
    notices=$stage/share/licenses/$package
    if [[ $kind == notice ]]; then
        cp -- "$downloaded" "$notices/${url##*/}"
        continue
    fi

    archive=${url##*/}
    stem=${archive%.conda}
    IFS=' ' read -r -a names <<< "$libraries"
    members=("${names[@]/#/lib/}")
    if [[ $package == mesalib ]]; then
        members+=("$icd")
    fi
    unzip -p "$downloaded" "pkg-$stem.tar.zst" | zstd -dc | \
        tar -xf - --ignore-zeros --no-same-owner -C "$stage" -- "${members[@]}"

    metadata=$work/$package
    mkdir -p -- "$metadata" "$notices"
    unzip -p "$downloaded" "info-$stem.tar.zst" | zstd -dc | \
        tar -xf - --ignore-zeros --no-same-owner -C "$metadata"
    if [[ -d $metadata/info/licenses ]]; then
        cp -a -- "$metadata/info/licenses/." "$notices/"
    fi
    cp -- "$metadata/info/about.json" "$stage/share/provenance/$package.json"
done < "$lock"

# The package's build-prefix path is absolute; retain its API version and make it relocatable.
sed -i -E 's@("library_path"[[:space:]]*:[[:space:]]*)"[^"]+"@\1"../../../lib/libvulkan_lvp.so"@' "$stage/$icd"
cp -- "$lock" "$stage/share/provenance/SOURCES.tsv"
printf '%s\n' "$fingerprint" > "$stage/share/provenance/.driver-inputs"
rm -rf -- "$prefix"
mv -T -- "$stage" "$prefix"
printf '%s\n' "$prefix"
