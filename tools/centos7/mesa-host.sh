#!/usr/bin/env bash
# Sourced by mesa.sh: generators run on Ubuntu, not in the EL7 sysroot.

_mesa_host_unpack() (
    local archive=$1 sha=$2 cache=$CENTOS7_CACHE/mesa-host dest work
    dest=$cache/$sha
    if [[ ! -d $dest ]]; then
        mkdir -p -- "$cache" || return 1
        work=$(mktemp -d -- "$cache/.extract.XXXXXXXX") || return 1
        trap 'rm -rf -- "$work"' EXIT
        curl --fail --silent --show-error --location --proto '=https' --proto-redir '=https' \
            --output "$work/package.deb" "https://archive.ubuntu.com/ubuntu/pool/$archive" || return 1
        if ! printf '%s  %s\n' "$sha" "$work/package.deb" | sha256sum --check --status; then
            printf 'mesa-host.sh: SHA-256 mismatch for %s\n' "$archive" >&2
            return 1
        fi
        dpkg-deb --extract "$work/package.deb" "$work/root" || return 1
        mv -T --update=none -- "$work/root" "$dest" || return 1
    fi
    printf '%s\n' "$dest"
)

_mesa_host_configure() {
    local modules=usr/lib/python3/dist-packages path archive sha dest extra=
    MESA_HOST_MESON=/usr/bin/meson
    MESA_HOST_NINJA=/usr/bin/ninja
    MESA_HOST_PYTHON=/usr/bin/python3
    if [[ ! -x $MESA_HOST_NINJA || ! -x $MESA_HOST_PYTHON ]]; then
        printf 'mesa-host.sh: Ubuntu ninja and python3 are required\n' >&2
        return 1
    fi

    # Ubuntu 26.04 packages; use the installed copies first. Each extracted
    # archive goes in the cache, never into the host's system Python paths.
    while read -r path archive sha; do
        [[ ! -e /usr/$path ]] || continue
        dest=$(_mesa_host_unpack "$archive" "$sha") || return 1
        extra=${extra:+$extra:}$dest/$modules
        if [[ $path == bin/meson ]]; then
            MESA_HOST_MESON=$dest/usr/bin/meson
        fi
    done <<EOF
bin/meson universe/m/meson/meson_1.10.1-1ubuntu2_all.deb 854f70286df0fa259e9e6c2c18cdfeb41276dc3afa4356f2a2605439baf31d5f
lib/python3/dist-packages/mako main/m/mako/python3-mako_1.3.10-3ubuntu0.1_all.deb 94edb5a076b26f6b87dc3bc52aec349790a369c0588c298c9e9f4f5266d479ff
lib/python3/dist-packages/markupsafe main/m/markupsafe/python3-markupsafe_3.0.3-1build1_amd64.deb 3580a536b61dd32b468468f371e3dba1fe39d8cc27ba0eec66e3cafd069ba1ca
lib/python3/dist-packages/yaml main/p/pyyaml/python3-yaml_6.0.3-1build1_amd64.deb 77271ce1fc2470f8b6b436f40fe55dd014d307f582d552209cac756f7f1b1a25
lib/python3/dist-packages/packaging main/p/python-packaging/python3-packaging_26.0-1_all.deb 6d9aef9116d8b055e3fd50d6b80cf69e61b2c8705246416d837c587f7613103d
EOF
    if [[ -n $extra ]]; then
        export PYTHONPATH="$extra${PYTHONPATH:+:$PYTHONPATH}"
    fi

    # Mesa finds this native shader compiler on PATH. Ubuntu's binary links
    # SPIRV-Tools statically, so no separate SPIR-V tools package is needed.
    if ! type -P glslangValidator >/dev/null; then
        dest=$(_mesa_host_unpack universe/g/glslang/glslang-tools_16.2.0-2_amd64.deb \
            2ad3ea819da071f1eff681415d35bc0af03e076ed5ff3993bffb558095adbb4d) || return 1
        export PATH="$dest/usr/bin:$PATH"
    fi
    export MESA_HOST_MESON MESA_HOST_NINJA MESA_HOST_PYTHON
}

_mesa_host_configure || return 1
unset -f _mesa_host_unpack _mesa_host_configure
