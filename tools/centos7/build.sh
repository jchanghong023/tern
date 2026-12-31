#!/usr/bin/env bash
set -euo pipefail

fail() { printf 'centos7 build: %s\n' "$*" >&2; exit 1; }

tools=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)
cd -- "$tools/../.."
[[ ${CENTOS7_CACHE:-} == /* ]] || fail 'set CENTOS7_CACHE to an absolute path'
[[ ${TERN_VERSION:-} == [0-9]* ]] || fail 'set TERN_VERSION without a leading v (e.g. 1.0.4)'
[[ -f $CENTOS7_CACHE/sysroot/.rpm-lock-sha256 && -f $CENTOS7_CACHE/cxx/.rpm-lock-sha256 ]] \
    || fail 'run tools/centos7/setup.sh first'
runtime=$CENTOS7_CACHE/driver/prefix/lib
[[ -f $runtime/libstdc++.so.6 && -f $runtime/libgcc_s.so.1 ]] \
    || fail 'run tools/centos7/driver.sh first'

# Keep the checkout's target/ and public release path. Separate intermediates
# because not all native build scripts (notably mlua-sys) track changes to CXX.
export CARGO_BUILD_BUILD_DIR="$PWD/target/centos7"
unset CARGO_TARGET_DIR CARGO_BUILD_TARGET_DIR TERN_BUILD_COMMIT
export CENTOS7_CACHE TERN_VERSION CARGO_INCREMENTAL=0
export PATH="$HOME/.cargo/bin:$PATH"
export CENTOS7_LINK_DIR="$CARGO_BUILD_BUILD_DIR/link"
mkdir -p -- "$CENTOS7_LINK_DIR"
ln -sfn -- "$runtime/libstdc++.so.6" "$CENTOS7_LINK_DIR/libstdc++.so"

export CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER="$tools/cc"
export CC_x86_64_unknown_linux_gnu="$tools/cc"
export CXX_x86_64_unknown_linux_gnu="$tools/cxx"
export AR_x86_64_unknown_linux_gnu=/usr/bin/ar
export PKG_CONFIG_x86_64_unknown_linux_gnu="$tools/pkg-config"
export PKG_CONFIG_ALLOW_CROSS_x86_64_unknown_linux_gnu=1

# Put the object digest in the rustc link argument so editing compat.c relinks
# Tern, without invalidating its dependencies or adding a shim to other bins.
obj=$(mktemp -- "$CENTOS7_LINK_DIR/compat.XXXXXX.o")
trap 'rm -f -- "$obj"' EXIT
"$tools/cc" -O2 -fPIC -c "$tools/compat.c" -o "$obj"
read -r digest _ < <(sha256sum < "$obj")
compat=$CENTOS7_LINK_DIR/compat-$digest.o
mv -f -- "$obj" "$compat"

# Keep these overrides local to the bundle. Cargo's package-specific settings
# take precedence over the release profile, including its wildcard for dependencies.
TERN_CENTOS7_X11_CORE=1 cargo rustc --release --locked --config unstable.shared-object-storage=false \
    --config 'profile.release.lto="fat"' \
    --config profile.release.codegen-units=1 \
    --config 'profile.release.package."*".codegen-units=1' \
    --config profile.release.package.stencil-macros.codegen-units=1 \
    --config profile.release.package.stencil-i18n-macros.codegen-units=1 \
    --config profile.release.build-override.codegen-units=1 \
    -p tern --bin tern --target x86_64-unknown-linux-gnu -- \
    -L "native=$CENTOS7_LINK_DIR" -C "link-arg=$compat"
