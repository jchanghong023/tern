#!/usr/bin/env bash
set -euo pipefail
export LC_ALL=C

fail() { printf 'mesa.sh: %s\n' "$*" >&2; exit 1; }
[[ ${CENTOS7_CACHE:-} == /* ]] || fail 'Set CENTOS7_CACHE to an absolute path.'
script=$(realpath -- "${BASH_SOURCE[0]}")
script_dir=${script%/*}
cache=$CENTOS7_CACHE/mesa
sysroot=$CENTOS7_CACHE/sysroot
driver=$CENTOS7_CACHE/driver/prefix
deps=$CENTOS7_CACHE/mesa-deps/prefix
headers=$deps/cxx/include
prefix=$cache/prefix
patch_file=$script_dir/mesa-no-present.patch

version=25.0.5
archive=mesa-$version.tar.xz
url=https://archive.mesa3d.org/$archive
# https://docs.mesa3d.org/relnotes/25.0.5.html
sha=c0d245dea0aa4b49f74b3d474b16542e4a8799791cd33d676c69f650ad4378d0

[[ -f $sysroot/.rpm-lock-sha256 ]] || fail 'Run setup.sh first.'
[[ -f $driver/lib/libLLVM.so.20.1 && -f $driver/lib/libstdc++.so.6 ]] || fail 'Run driver.sh first.'
[[ -x $deps/bin/llvm-config && -x $deps/bin/pkg-config && -d $headers ]] || fail 'Run mesa-deps.sh first.'
mkdir -p -- "$cache"
exec 9>"$cache/.lock"
flock 9

fingerprint=$(sha256sum -- "$script" "$patch_file" "$script_dir/mesa-host.sh" \
    "$sysroot/.rpm-lock-sha256" "$driver/share/provenance/.driver-inputs" \
    "$deps/.mesa-deps-inputs" | sha256sum)
if [[ -f $prefix/.mesa-inputs && $(<"$prefix/.mesa-inputs") == "$fingerprint" ]]; then
    printf '%s\n' "$prefix"
    exit 0
fi

# Provides the build-machine tools; none of their headers or libraries are target inputs.
source "$script_dir/mesa-host.sh" >&2
work=$(mktemp -d -- "$cache/.build.XXXXXXXX")
cleanup() {
    local status=$? log=$work/build/meson-logs/meson-log.txt
    if ((status != 0)) && [[ -f $log ]]; then
        local saved=$cache/logs/meson-${work##*.}.log
        if ! mkdir -p -- "$cache/logs" || ! mv -T -- "$log" "$saved"; then
            printf 'mesa.sh: could not archive Meson log; retained %s\n' "$log" >&2
            return "$status"
        fi
        printf 'mesa.sh: retained Meson log at %s\n' "$saved" >&2
    fi
    rm -rf -- "$work"
}
trap cleanup EXIT
stage=$work/prefix

if [[ ! -f $cache/$archive ]]; then
    curl -fLsS --proto '=https' --proto-redir '=https' --output "$work/$archive" "$url"
    printf '%s  %s\n' "$sha" "$work/$archive" | sha256sum --check --status || fail "SHA-256 mismatch for $url."
    mv -T -- "$work/$archive" "$cache/$archive"
else
    printf '%s  %s\n' "$sha" "$cache/$archive" | sha256sum --check --status ||
        fail "SHA-256 mismatch for $cache/$archive."
fi
tar --no-same-owner -xf "$cache/$archive" -C "$work"
src=$work/mesa-$version
patch --batch --forward --fuzz=0 -d "$src" -p1 < "$patch_file" >&2

# Use the EL7 libc sysroot, but match the private LLVM's C++11 ABI. The EL7
# devtoolset headers force the old C++ ABI even when given an explicit define.
unset CPATH C_INCLUDE_PATH CPLUS_INCLUDE_PATH OBJC_INCLUDE_PATH LIBRARY_PATH COMPILER_PATH GCC_EXEC_PREFIX
clang=(/usr/bin/clang --no-default-config --target=x86_64-unknown-linux-gnu
    "--sysroot=$sysroot" "--gcc-install-dir=$sysroot/usr/lib/gcc/x86_64-redhat-linux/4.8.5" -march=x86-64)
link_args=("-L$deps/lib" "-Wl,-rpath-link,$driver/lib")

# Meson machine files use single-quoted strings, including for paths with spaces.
meson_array() {
    local arg delim=
    printf '['
    for arg; do
        arg=${arg//\\/\\\\}
        arg=${arg//\'/\\\'}
        printf "%s'%s'" "$delim" "$arg"
        delim=', '
    done
    printf ']'
}
# Select the linker separately: Meson makes unused Clang arguments fatal in
# compile-only feature checks, which must not receive cc's --ld-path option.
cat > "$work/cross.ini" <<EOF
[binaries]
c = $(meson_array "${clang[@]}")
cpp = $(meson_array "${clang[@]}" --driver-mode=g++)
c_ld = '/usr/bin/ld'
cpp_ld = '/usr/bin/ld'
ar = '/usr/bin/ar'
strip = '/usr/bin/strip'
pkg-config = $(meson_array "$deps/bin/pkg-config")
llvm-config = $(meson_array "$deps/bin/llvm-config")
python3 = $(meson_array "$MESA_HOST_PYTHON")

[properties]
needs_exe_wrapper = true

[built-in options]
# Gallium's u_tests.c uses <libsync.h>, which Mesa ships under src/util.
c_args = $(meson_array "-ffile-prefix-map=$work=." -idirafter "$src/src/util")
cpp_args = $(meson_array "-ffile-prefix-map=$work=." -nostdinc++ -isystem "$headers" -isystem "$headers/x86_64-conda-linux-gnu" -isystem "$headers/backward")
c_link_args = $(meson_array "${link_args[@]}")
cpp_link_args = $(meson_array "${link_args[@]}")

[host_machine]
system = 'linux'
cpu_family = 'x86_64'
cpu = 'x86_64'
endian = 'little'
EOF
cat > "$work/native.ini" <<EOF
[binaries]
python3 = $(meson_array "$MESA_HOST_PYTHON")
EOF
llvm_rtti=$("$deps/bin/llvm-config" --has-rtti)
rtti=false
if [[ $llvm_rtti == YES ]]; then rtti=true; fi

# libvulkan_wsi is archived into the Lavapipe DSO, not a replaceable module.
# swrast Vulkan selects its own internal llvmpipe even with no GL Gallium drivers.
NINJA="$MESA_HOST_NINJA" "$MESA_HOST_MESON" setup "$work/build" "$src" \
    --native-file "$work/native.ini" --cross-file "$work/cross.ini" \
    --buildtype=release --wrap-mode=nofallback --prefix=/usr --libdir=lib \
    -Dauto_features=disabled -Dplatforms=x11 -Dvulkan-drivers=swrast '-Dgallium-drivers=[]' \
    -Dopengl=false -Dglx=disabled -Dllvm=enabled -Dshared-llvm=enabled -Dcpp_rtti="$rtti" \
    -Dexpat=enabled -Dxmlconfig=enabled -Dshader-cache=enabled -Dzstd=enabled >&2

target=src/gallium/targets/lavapipe
icd=lvp_icd.x86_64.json
"$MESA_HOST_NINJA" -C "$work/build" -j "${JOBS:-4}" "$target/libvulkan_lvp.so" "$target/$icd" >&2
install -Dm755 -- "$work/build/$target/libvulkan_lvp.so" "$stage/lib/libvulkan_lvp.so"
patchelf --set-rpath '$ORIGIN' "$stage/lib/libvulkan_lvp.so"
readelf -W --version-info "$stage/lib/libvulkan_lvp.so" | awk '
    /Version needs section/ { needs=1 }
    needs && /Name: GLIBC_/ {
        match($0, /GLIBC_[^[:space:]]+/)
        version=substr($0, RSTART, RLENGTH)
        split(substr(version, 7), v, /\./)
        if (version !~ /^GLIBC_[0-9]+\.[0-9]+(\.[0-9]+)?$/ ||
            v[1]+0 > 2 || (v[1]+0 == 2 && (v[2]+0 > 17 || (v[2]+0 == 17 && v[3]+0 > 0)))) {
            print "mesa.sh: unsupported glibc requirement " version > "/dev/stderr"
            bad=1
        }
    }
    END { exit bad }
'

mkdir -p -- "$stage/share/vulkan/icd.d"
jq '.ICD.library_path = "../../../lib/libvulkan_lvp.so"' "$work/build/$target/$icd" \
    > "$stage/share/vulkan/icd.d/$icd"
notices=$stage/share/licenses/mesa
install -Dm644 -- "$src/docs/license.rst" "$notices/docs/license.rst"
cp -a -- "$src/licenses" "$notices/"
patch_sha=$(sha256sum < "$patch_file")
printf 'artifact\tsha256\tsource\n%s\t%s\t%s\n%s\t%s\t%s\n' \
    "$archive" "$sha" "$url" "${patch_file##*/}" "${patch_sha%% *}" "tools/centos7/${patch_file##*/}" \
    > "$stage/mesa.provenance"
printf '%s\n' "$fingerprint" > "$stage/.mesa-inputs"
rm -rf -- "$prefix"
mv -T -- "$stage" "$prefix"
printf '%s\n' "$prefix"
