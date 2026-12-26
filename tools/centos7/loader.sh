#!/usr/bin/env bash
set -euo pipefail

: "${CENTOS7_CACHE:?Set CENTOS7_CACHE to an absolute cache directory}"
if [[ $CENTOS7_CACHE != /* ]]; then
    printf '%s\n' 'CENTOS7_CACHE must be an absolute path' >&2
    exit 1
fi
script_dir=$(dirname -- "$(realpath -- "${BASH_SOURCE[0]}")")
sysroot=$CENTOS7_CACHE/sysroot
root=$CENTOS7_CACHE/loader
sources=$root/sources
if [[ ! -f $sysroot/usr/lib64/libstdc++.so.6 ]]; then
    printf '%s\n' 'Run bash tools/centos7/setup.sh before loader.sh' >&2
    exit 1
fi
mkdir -p -- "$sources"
exec 9>"$root/.prepare.lock"
flock 9
work=$(mktemp -d "$root/.prepare.XXXXXXXX")
trap 'rm -rf -- "$work"' EXIT
stage=$work/prefix
provenance=$stage/share/provenance
mkdir -p -- "$stage/lib" "$stage/include" "$provenance"

fetch() {
    local id=$1 file=$2 sha=$3 url=$4 cached=$sources/$2
    if [[ -f $cached ]]; then
        printf '%s  %s\n' "$sha" "$cached" | sha256sum -c
    else
        curl -fLsS --proto '=https' --proto-redir '=https' "$url" -o "$work/$file"
        printf '%s  %s\n' "$sha" "$work/$file" | sha256sum -c
        mv -- "$work/$file" "$cached"
    fi
    printf 'artifact\tsha256\turl\n%s\t%s\t%s\n' "$file" "$sha" "$url" > "$provenance/$id.tsv"
}

loader=libvulkan-loader-1.4.328.1-h5279c79_0.conda
fetch vulkan-loader "$loader" bbabc5c48b63ff03f440940a11d4648296f5af81bb7630d98485405cd32ac1ce \
    "https://conda.anaconda.org/conda-forge/linux-64/$loader"
mkdir -p -- "$work/loader"
unzip -p "$sources/$loader" 'pkg-*.tar.zst' | tar --zstd --no-same-owner -xf - -C "$work/loader"
unzip -p "$sources/$loader" 'info-*.tar.zst' | tar --zstd --no-same-owner -xf - -C "$work/loader"
cp -a -- "$work/loader/lib/"libvulkan.so* "$stage/lib/"
install -Dm644 -- "$work/loader/info/licenses/LICENSE.txt" "$stage/share/licenses/vulkan-loader/LICENSE.txt"
install -m644 -- "$work/loader/info/index.json" "$provenance/vulkan-loader-conda-index.json"

headers=Vulkan-Headers-vulkan-sdk-1.4.328.1
fetch vulkan-headers "$headers.tar.gz" c465aa56757e7746ac707f582b6e2d51546569a4a2488c1172fb543aa5fdfc2c \
    'https://codeload.github.com/KhronosGroup/Vulkan-Headers/tar.gz/refs/tags/vulkan-sdk-1.4.328.1'
tar --no-same-owner -xzf "$sources/$headers.tar.gz" -C "$work"
cp -a -- "$work/$headers/include/". "$stage/include/"
install -Dm644 -- "$work/$headers/LICENSE.md" "$stage/share/licenses/vulkan-headers/LICENSE.md"
cp -a -- "$work/$headers/LICENSES" "$stage/share/licenses/vulkan-headers/"

# Build the offline GLSL compiler against the stock EL7 C++ runtime.
shader=glslang-8.13.3743
fetch glslang "$shader.tar.gz" 639ebec56f1a7402f2fa094469a5ddea1eceecfaf2e9efe361376a0f73a7ee2f \
    'https://codeload.github.com/KhronosGroup/glslang/tar.gz/refs/tags/8.13.3743'
mkdir -p -- "$work/cxx-lib"
ln -s -- "$sysroot/usr/lib64/libstdc++.so.6" "$work/cxx-lib/libstdc++.so"
tar --no-same-owner -xzf "$sources/$shader.tar.gz" -C "$work"
cmake -S "$work/$shader" -B "$work/shader-build" -G Ninja \
    -DCMAKE_SYSTEM_NAME=Linux -DCMAKE_SYSTEM_PROCESSOR=x86_64 \
    -DCMAKE_TRY_COMPILE_TARGET_TYPE=STATIC_LIBRARY \
    -DCMAKE_C_COMPILER="$script_dir/cc" \
    -DCMAKE_CXX_COMPILER="$script_dir/cc;--driver-mode=g++" \
    -DCMAKE_EXE_LINKER_FLAGS="-L\"$work/cxx-lib\"" \
    -DCMAKE_POLICY_VERSION_MINIMUM=3.5 -DCMAKE_BUILD_TYPE=Release \
    -DBUILD_EXTERNAL=OFF -DBUILD_TESTING=OFF -DENABLE_CTEST=OFF \
    -DENABLE_HLSL=OFF -DENABLE_OPT=OFF -DENABLE_SPVREMAPPER=OFF -DSKIP_GLSLANG_INSTALL=ON
cmake --build "$work/shader-build" --target glslangValidator --parallel "${JOBS:-4}"
install -Dm755 -- "$work/shader-build/StandAlone/glslangValidator" "$stage/bin/glslangValidator"
install -Dm644 -- "$work/$shader/LICENSE.txt" "$stage/share/licenses/glslang/LICENSE.txt"

if [[ -d $root/prefix ]]; then
    cp -a -- "$stage/." "$root/prefix/"
else
    mv -T -- "$stage" "$root/prefix"
fi
printf '%s\n' "$root/prefix"
