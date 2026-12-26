#!/usr/bin/env bash
set -euo pipefail

fail() { printf 'mesa-deps.sh: %s\n' "$*" >&2; exit 1; }
[[ ${CENTOS7_CACHE:-} == /* ]] || fail 'Set CENTOS7_CACHE to an absolute path.'

script=${BASH_SOURCE[0]}
kit=$(dirname -- "$script")
lock=$kit/mesa-deps.lock.tsv
driver_lock=$kit/driver.lock.tsv
sysroot=$CENTOS7_CACHE/sysroot
driver=$CENTOS7_CACHE/driver
cache=$CENTOS7_CACHE/mesa-deps
prefix=$cache/prefix
stamp=$prefix/.mesa-deps-inputs
[[ -f $sysroot/.rpm-lock-sha256 ]] || fail 'Run setup.sh first.'
[[ -f $driver/prefix/lib/libLLVM.so.20.1 ]] || fail 'Prepare the private driver libraries first.'

mkdir -p -- "$cache"
exec 9>"$cache/.lock"
flock 9
fingerprint=$(cat -- "$script" "$lock" "$driver_lock" "$sysroot/.rpm-lock-sha256" | sha256sum)
if [[ -f $stamp && $(<"$stamp") == "$fingerprint" ]]; then
    printf '%s\n' "$prefix"
    exit 0
fi

work=$(mktemp -d -- "$cache/.prepare.XXXXXX")
trap 'rm -rf -- "$work"' EXIT
stage=$work/prefix
mkdir -p -- "$cache/downloads" "$stage/bin" "$stage/lib/pkgconfig"

declare -A driver_urls driver_digests
while IFS=$'\t' read -r kind package url sha _; do
    [[ $kind == package ]] || continue
    driver_urls[$package]=$url
    driver_digests[$package]=$sha
done < "$driver_lock"

check_sha() { printf '%s  %s\n' "$1" "$2" | sha256sum --check --status; }
while IFS=$'\t' read -r package url sha paths; do
    case $package in ''|\#*) continue ;; esac
    if [[ $url == - ]]; then
        url=${driver_urls[$package]}
        sha=${driver_digests[$package]}
        archive=$driver/downloads/$sha
    else
        archive=$cache/downloads/$sha
    fi
    if [[ ! -f $archive ]] || ! check_sha "$sha" "$archive"; then
        # Never write the runtime download cache; only reuse its verified archives.
        archive=$cache/downloads/$sha
        if [[ ! -f $archive ]] || ! check_sha "$sha" "$archive"; then
            curl --fail --silent --show-error --location --proto '=https' --proto-redir '=https' \
                --output "$work/download" "$url"
            check_sha "$sha" "$work/download" || fail "SHA-256 mismatch for $url."
            mv -fT -- "$work/download" "$archive"
        fi
    fi
    stem=${url##*/}
    stem=${stem%.conda}
    read -r -a members <<< "$paths"
    unzip -p "$archive" "pkg-$stem.tar.zst" | zstd -dc | \
        tar -xf - --ignore-zeros --no-same-owner -C "$stage" --wildcards -- "${members[@]}"
    if [[ $package == libstdcxx-devel_linux-64 ]]; then
        mkdir -- "$stage/cxx"
        mv -- "$stage"/lib/gcc/x86_64-conda-linux-gnu/*/include/c++ "$stage/cxx/include"
        rm -r -- "$stage/lib/gcc"
    fi
done < "$lock"

# Reuse the versioned runtime libraries instead of extracting a second copy.
while read -r link soname; do
    [[ -f $driver/prefix/lib/$soname ]] || fail "Missing private driver library $soname."
    ln -s -- "../../../driver/prefix/lib/$soname" "$stage/lib/$link"
done <<'LIBS'
libLLVM-20.so libLLVM.so.20.1
libLLVM.so.20.1 libLLVM.so.20.1
libstdc++.so libstdc++.so.6
libstdc++.so.6 libstdc++.so.6
libgcc_s.so libgcc_s.so.1
libgcc_s.so.1 libgcc_s.so.1
libexpat.so libexpat.so.1
libdrm.so libdrm.so.2
libxcb.so libxcb.so.1
libxcb-dri3.so libxcb-dri3.so.0
libxcb-present.so libxcb-present.so.0
libxcb-randr.so libxcb-randr.so.0
libxcb-shm.so libxcb-shm.so.0
libxcb-sync.so libxcb-sync.so.1
libxcb-xfixes.so libxcb-xfixes.so.0
libX11-xcb.so libX11-xcb.so.1
libXdmcp.so libXdmcp.so.6
libxshmfence.so libxshmfence.so.1
libzstd.so libzstd.so.1
libSPIRV-Tools.so libSPIRV-Tools.so
LIBS

# Make archived .pc paths relocatable, including embedded conda include flags.
pcdir=$stage/lib/pkgconfig
for pc in "$pcdir"/*.pc; do
    contents=$(<"$pc")
    original_prefix=$(sed -n 's/^prefix=//p' "$pc")
    printf '%s\n' "${contents//"$original_prefix"/'${pcfiledir}/../..'}" > "$pc"
done
# Mesa's SPIR-V validation only needs the core shared library, like the runtime ICD.
sed -i 's/-lSPIRV-Tools-opt -lSPIRV-Tools -lSPIRV-Tools-link/-lSPIRV-Tools/' "$pcdir/SPIRV-Tools.pc"

# Baseline X11, XCB dependencies and zlib come from the EL7 sysroot.
for pc in "$sysroot/usr/lib64/pkgconfig/"{x11,xau,xcb-dri2,xcb-render,xcb-shape,zlib}.pc \
          "$sysroot/usr/share/pkgconfig/"{xproto,kbproto}.pc; do
    sed 's@=/usr@=${pcfiledir}/../../../../sysroot/usr@' "$pc" > "$pcdir/${pc##*/}"
done

cat > "$stage/bin/pkg-config" <<'PKGCONF'
#!/usr/bin/env bash
set -euo pipefail
unset PKG_CONFIG_PATH PKG_CONFIG_SYSROOT_DIR PKG_CONFIG_SYSTEM_LIBRARY_PATH PKG_CONFIG_SYSTEM_INCLUDE_PATH
export PKG_CONFIG_LIBDIR="${BASH_SOURCE[0]%/*}/../lib/pkgconfig"
exec /usr/bin/pkg-config "$@"
PKGCONF
chmod +x -- "$stage/bin/pkg-config"

printf '%s\n' "$fingerprint" > "$stage/.mesa-deps-inputs"
rm -rf -- "$prefix"
mv -T -- "$stage" "$prefix"
printf '%s\n' "$prefix"
