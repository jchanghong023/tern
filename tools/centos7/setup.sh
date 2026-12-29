#!/usr/bin/env bash
set -euo pipefail

fail() { printf 'centos7 setup: %s\n' "$*" >&2; exit 1; }

. /etc/os-release
[[ ${ID:-} == ubuntu && ${VERSION_ID:-} == 26.04 && $(uname -m) == x86_64 ]] ||
    fail 'Ubuntu 26.04 x86_64 is required.'
[[ ${CENTOS7_CACHE:-} == /* ]] || fail 'Set CENTOS7_CACHE to an absolute cache directory.'
base=$(dirname -- "${BASH_SOURCE[0]}")
lock=$base/rpms.lock
locale_lock=$base/x11-locale.lock.tsv

# Only the dependencies used by setup, the build and the offline bundle.
packages=(binutils ca-certificates clang cmake cpio curl fonts-dejavu-core fonts-noto-cjk gcc jq libc6-dev
    make ninja-build patchelf pkg-config rpm2cpio unzip zstd)
missing=()
for package in "${packages[@]}"; do
    if [[ $(dpkg-query -W -f='${db:Status-Status}' "$package" 2>/dev/null) != installed ]]; then
        missing+=("$package")
    fi
done
if ((${#missing[@]})); then
    install=(apt-get install --yes --no-install-recommends --no-remove --no-upgrade "${missing[@]}")
    if ((EUID != 0)); then
        printf 'Missing Ubuntu packages. Run as root, then rerun setup as your regular user:\n  apt-get update\n ' >&2
        printf ' %q' "${install[@]}" >&2
        printf '\n' >&2
        exit 1
    fi
    apt-get update
    "${install[@]}"
fi

mkdir -p -- "$CENTOS7_CACHE/rpms"
cache=$(realpath -- "$CENTOS7_CACHE")
exec 9>>"$cache/.setup.lock"
flock 9
# The bundle-only locale RPM must not invalidate the compiler or Mesa inputs.
fingerprint=$(sha256sum < "$lock")
fingerprint=${fingerprint%% *}

# Publish only complete trees. Never replace data already in those paths.
for tree in sysroot cxx; do
    dest=$cache/$tree
    if [[ -e $dest || -L $dest ]]; then
        [[ ! -L $dest && -f $dest/.rpm-lock-sha256 && $(<"$dest/.rpm-lock-sha256") == "$fingerprint" ]] ||
            fail "Existing $dest does not match rpms.lock; use a new CENTOS7_CACHE."
    fi
done
work=$(mktemp -d "$cache/.setup.XXXXXXXX")
trap 'rm -rf -- "$work"' EXIT
mkdir -- "$work/sysroot" "$work/cxx" "$work/devtoolset"

# Vault URLs and SHA-256 are pinned from the verified EL7 and SCL archives.
for rpm_lock in "$lock" "$locale_lock"; do
    while IFS=$'\t' read -r package sha url tree; do
        [[ $package != rpm ]] || continue
        rpm=$cache/rpms/$package
        if [[ ! -f $rpm ]]; then
            curl --fail --silent --show-error --location --proto '=https' --proto-redir '=https' \
                --output "$work/$package" "$url"
            printf '%s  %s\n' "$sha" "$work/$package" | sha256sum --check --status ||
                fail "SHA-256 mismatch for download $package."
            mv -T --update=none-fail -- "$work/$package" "$rpm"
        else
            printf '%s  %s\n' "$sha" "$rpm" | sha256sum --check --status ||
                fail "SHA-256 mismatch for cached $rpm; remove that RPM before rerunning."
        fi
        [[ $tree != x11-locale && ! -d $cache/$tree ]] || continue
        dest=$work/$tree
        [[ $tree != cxx ]] || dest=$work/devtoolset
        (cd "$dest" && rpm2cpio "$rpm" | cpio -idm --quiet --no-absolute-filenames --no-preserve-owner)
    done < "$rpm_lock"
done

if [[ ! -d $cache/sysroot ]]; then
    # GCC ships absolute libgcc symlinks that would otherwise resolve on Ubuntu.
    while IFS= read -r -d '' link; do
        target=$(readlink -- "$link")
        relative=$(realpath -ms --relative-to="${link%/*}" -- "$work/sysroot$target")
        ln -sfn -- "$relative" "$link"
    done < <(find "$work/sysroot" -type l -lname '/*' -print0)
fi
if [[ ! -d $cache/cxx ]]; then
    mv -- "$work/devtoolset/opt/rh/devtoolset-11/root/usr/include/c++/11" "$work/cxx/include"
fi
for tree in sysroot cxx; do
    [[ ! -d $cache/$tree ]] || continue
    printf '%s\n' "$fingerprint" > "$work/$tree/.rpm-lock-sha256"
    mv -T --update=none-fail -- "$work/$tree" "$cache/$tree"
done
printf 'CentOS 7 inputs: %s/sysroot and %s/cxx/include\n' "$cache" "$cache"
