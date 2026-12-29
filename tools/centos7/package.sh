#!/bin/bash
set -euo pipefail
export LC_ALL=C
unset CDPATH TAR_OPTIONS GZIP
umask 022

fail() { printf 'package.sh: %s\n' "$*" >&2; exit 1; }
(( $# == 0 )) || fail 'usage: bash tools/centos7/package.sh (set CENTOS7_CACHE and TERN_VERSION)'
[[ ${CENTOS7_CACHE:-} == /* ]] || fail 'CENTOS7_CACHE must be an absolute path'
[[ ${TERN_VERSION:-} =~ ^[0-9]+\.[0-9]+\.[0-9]+([+-][A-Za-z0-9][A-Za-z0-9.+-]*)?$ ]] || fail 'TERN_VERSION must be a version without a leading v'
cache=$(realpath -e -- "$CENTOS7_CACHE")
base=$(dirname -- "$(realpath -e -- "$0")")
cd -- "$base/../.."
root=$PWD
input=target/x86_64-unknown-linux-gnu/release/tern
sysroot=$(realpath -e -- "$cache/sysroot")
driver=$(realpath -e -- "$cache/driver/prefix")
mesa=$(realpath -e -- "$cache/mesa/prefix")
loader=$(realpath -e -- "$cache/loader/prefix")
readonly bundle_dir=tern-$TERN_VERSION-centos7-x86_64
readonly archive=$bundle_dir.tar.gz
[[ -f $input ]] || fail "missing Tern release ELF: $input"
{
    IFS= read -r _
    IFS=$'\t' read -r locale_rpm locale_sha locale_url _
} < "$base/x11-locale.lock.tsv"
locale_archive=$cache/rpms/$locale_rpm
[[ -f $locale_archive ]] || fail "missing $locale_rpm; run setup.sh first"
printf '%s  %s\n' "$locale_sha" "$locale_archive" | sha256sum --check --status ||
    fail "SHA-256 mismatch for $locale_archive; remove that RPM before rerunning setup.sh"

mkdir -p -- dist
out=$root/dist
exec 9<"$out"
flock 9
for file in "$out/$archive" "$out/$archive.sha256"; do
    [[ ! -L $file && ( ! -e $file || -f $file ) ]] || fail "output is not a regular file: $file"
done
work=$(mktemp -d "$out/.package.XXXXXXXX")
trap 'rm -rf -- "$work"' EXIT
stage=$work/$bundle_dir
mkdir -p -- "$stage"/{bin,lib,icd,layers,share/X11,licenses,provenance/centos7}
sources=$stage/SOURCES.tsv
printf 'bundle_path\tinput_path\tsha256\torigin\n' > "$sources"

record() {
    local output=$1 input=$2 origin=$3 sum=-
    if [[ -f $output && ! -L $output ]]; then sum=$(sha256sum < "$output"); sum=${sum%% *}; fi
    printf '%s\t%s\t%s\t%s\n' "${output#"$stage/"}" "$input" "$sum" "$origin" >> "$sources"
}

install -m 0755 -- "$input" "$stage/bin/tern"
# Match the upstream stripped Linux payload. RPATH also finds dlopened
# libraries without exporting LD_LIBRARY_PATH to terminal commands.
strip --strip-unneeded -- "$stage/bin/tern"
patchelf --force-rpath --set-rpath '$ORIGIN/../lib' "$stage/bin/tern"
sha256sum -- "$input" > "$stage/provenance/tern-input.sha256"
record "$stage/bin/tern" "$input" 'Tern input (staged copy stripped and RPATH set)'
for notice in LICENSE THIRD-PARTY-NOTICES.txt; do
    install -m 0644 -- "$notice" "$stage/$notice"
    record "$stage/$notice" "$notice" Tern
done
for script in run.csh run-fast.csh run-safe.csh diagnose.csh; do
    install -m 0755 -- "$base/$script" "$stage/$script"
    record "$stage/$script" "tools/centos7/$script" Tern
done
for file in diagnose.sh README.md; do
    install -m 0644 -- "$base/$file" "$stage/$file"
    record "$stage/$file" "tools/centos7/$file" Tern
done
for script in launch.sh with-xdg-runtime.sh; do
    install -m 0755 -- "$base/$script" "$stage/bin/$script"
    record "$stage/bin/$script" "tools/centos7/$script" Tern
done

# Ship only the patched ICD. Keep the original archive's deterministic cache timestamp.
manifest=share/vulkan/icd.d/lvp_icd.x86_64.json
jq -e 'select(.ICD.library_path | split("/")[-1] == "libvulkan_lvp.so") | .ICD.library_path = "../lib/libvulkan_lvp.so"' \
    "$mesa/$manifest" > "$stage/icd/lvp_icd.json"
record "$stage/icd/lvp_icd.json" "mesa/prefix/$manifest" 'patched Mesa (relative library path)'
source_mtime=$(stat -Lc %Y -- "$driver/lib/libvulkan_lvp.so")
[[ $source_mtime =~ ^[1-9][0-9]*$ ]] || fail 'Lavapipe needs a positive mtime for its disk cache'
for component in driver loader; do
    cp -a -- "${!component}/share/licenses" "$stage/licenses/$component"
    cp -a -- "${!component}/share/provenance" "$stage/provenance/$component"
done
cp -a -- "$mesa/share/licenses/mesa" "$stage/licenses/mesa"
record "$stage/licenses/mesa" 'mesa/prefix/share/licenses/mesa' 'rebuilt Mesa source licenses'
install -Dm 0644 -- "$mesa/mesa.provenance" "$stage/provenance/mesa/mesa.provenance"
record "$stage/provenance/mesa/mesa.provenance" 'mesa/prefix/mesa.provenance' 'patched Mesa source and patch'

cp -a -- "$sysroot/usr/share/X11/xkb" "$stage/share/X11/xkb"

# Use the verified CentOS 7 RPM, not data extracted by a previous run.
mkdir -p -- "$work/locale-rpm" "$stage/licenses/centos7/$locale_rpm"
(
    cd -- "$work/locale-rpm"
    rpm2cpio "$locale_archive" | cpio -idm --quiet --no-absolute-filenames --no-preserve-owner
    cp -a --parents -- usr/share/doc "$stage/licenses/centos7/$locale_rpm"
)
locale=$stage/share/X11/locale
mv -- "$work/locale-rpm/usr/share/X11/locale" "$locale"
printf '\nC.utf8\t\ten_US.UTF-8\n' >> "$locale/locale.alias"
record "$locale" "$locale_rpm:usr/share/X11/locale" "$locale_rpm"
record "$locale/locale.alias" "$locale_rpm:usr/share/X11/locale/locale.alias" "$locale_rpm (added C.utf8 alias)"

# libxkbcommon expands %S using the bundle's XLOCALEDIR. Keep the includes in
# place so locale-specific rules still follow the shared table.
compose_include='^([[:blank:]]*include[[:blank:]]+")/usr/share/X11/locale/'
grep -lZE -- "$compose_include" "$locale"/*/Compose > "$work/compose-includes"
while IFS= read -r -d '' compose; do
    sed -Ei "s|$compose_include|\1%S/|" "$compose"
    record "$compose" "$locale_rpm:usr/share/X11/locale/${compose#"$locale/"}" "$locale_rpm (relocated Compose include)"
done < "$work/compose-includes"

# Keep the collection intact: the portable scanner selects the SC face by
# family, not the first (Japanese) face. launch.sh adds share to XDG_DATA_DIRS.
stage_font() {
    local package=$1 font=$2 notice=/usr/share/doc/$1/copyright
    local origin="$package (provenance/noarch-data.tsv)"
    install -Dm 0644 -- "$font" "$stage/share/fonts/${font##*/}"
    record "$stage/share/fonts/${font##*/}" "$font" "$origin"
    install -Dm 0644 -- "$notice" "$stage/licenses/$package/copyright"
    record "$stage/licenses/$package/copyright" "$notice" "$origin"
}
stage_font fonts-dejavu-core /usr/share/fonts/truetype/dejavu/DejaVuSans.ttf
stage_font fonts-noto-cjk /usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc
{
    printf 'binary_package\tversion\tarchitecture\tsource_package\tsource_version\n'
    dpkg-query -W -f='${binary:Package}\t${Version}\t${Architecture}\t${source:Package}\t${source:Version}\n' \
        fonts-dejavu-core fonts-noto-cjk
} > "$stage/provenance/noarch-data.tsv"

host_glibc() {
    case $1 in
        ld-linux-x86-64.so.2|libc.so.6|libm.so.6|libpthread.so.0|libdl.so.2|librt.so.1|libresolv.so.2|libutil.so.1|libanl.so.1|libnsl.so.1|libcrypt.so.1|libBrokenLocale.so.1|libthread_db.so.1|libnss_*.so.2) return 0 ;;
        *) return 1 ;;
    esac
}

roots=("$driver/lib" "$loader/lib" "$sysroot/usr/lib64" "$sysroot/lib64")
declare -A installed=() rpm_inputs=([share/X11/xkb/rules/base]=usr/share/X11/xkb/rules/base)
queue=("$stage/bin/tern")

add_library() {
    local soname=$1 pinned=${2-} dir path= prefix target basename entry
    [[ $soname =~ ^[A-Za-z0-9_.+-]+\.so(\.[A-Za-z0-9_.+-]+)?$ ]] || fail "invalid library name: $soname ($consumer)"
    if host_glibc "$soname"; then return; fi
    if [[ -z $pinned && -v 'installed[$soname]' ]]; then return; fi
    if [[ -n $pinned ]]; then
        dir=$pinned
        path=$dir/$soname
    else
        for dir in "${roots[@]}"; do
            if [[ -e $dir/$soname || -L $dir/$soname ]]; then path=$dir/$soname; break; fi
        done
    fi
    [[ -n $path && -f $path ]] || fail "missing private library $soname required by $consumer"
    case $dir in
        "$mesa/lib") prefix=$mesa ;;
        "$driver/lib") prefix=$driver ;;
        "$loader/lib") prefix=$loader ;;
        *) prefix=$sysroot ;;
    esac
    target=$(realpath -e -- "$path")
    [[ $target == "$prefix/"* ]] || fail "library escapes its prefix: $path"
    basename=${target##*/}
    if host_glibc "$basename"; then fail "glibc cannot be a private library: $path"; fi
    for entry in "$basename" "$soname"; do
        if [[ -v 'installed[$entry]' ]]; then
            [[ ${installed[$entry]} == "$target" ]] || fail "conflicting private library $entry ($consumer)"
            continue
        fi
        installed[$entry]=$target
        if [[ $entry == "$basename" ]]; then
            local staged=$stage/lib/$entry rpath
            install -m 0644 -- "$target" "$staged"
            if [[ $prefix == "$sysroot" ]]; then
                # CentOS RPMs can embed /usr/lib64 (libxkbcommon-x11).
                # Redirect absolute search paths on the copy, not the cache.
                rpath=$(patchelf --print-rpath "$staged")
                if [[ :$rpath == *:/* ]]; then
                    patchelf --force-rpath --set-rpath '$ORIGIN' "$staged"
                fi
            fi
            queue+=("$staged")
        else
            ln -s -- "$basename" "$stage/lib/$entry"
        fi
        case $prefix in
            "$mesa") record "$stage/lib/$entry" "mesa/prefix/lib/$entry" 'provenance/mesa/mesa.provenance' ;;
            "$driver") record "$stage/lib/$entry" "driver/prefix/lib/$entry" 'provenance/driver/' ;;
            "$loader") record "$stage/lib/$entry" "loader/prefix/lib/$entry" 'provenance/loader/' ;;
            *) if [[ $entry == "$basename" ]]; then
                   rpm_inputs[lib/$entry]=${target#"$sysroot/"}
               else
                   rpm_inputs[lib/$entry]=${path#"$sysroot/"}
               fi ;;
        esac
    done
}

# Runtime loads these by SONAME; their closure is walked just like DT_NEEDED.
consumer='Tern Vulkan/X11/xkb runtime'
add_library libvulkan.so.1 "$loader/lib"
add_library libvulkan_lvp.so "$mesa/lib"
add_library libX11.so.6
# EL7's libxkbcommon-x11 resolves keymap atom names serially on a keyboard
# change. Pin the batching implementation and its matching XCB transport.
for soname in libxcb.so.1 libxcb-xkb.so.1 libxkbcommon.so.0 libxkbcommon-x11.so.0; do
    add_library "$soname" "$driver/lib"
done
for ((i=0; i<${#queue[@]}; i++)); do
    file=${queue[i]}
    consumer=${file#"$stage/"}
    dynamic=$(readelf -dW -- "$file")
    while IFS= read -r lib; do
        [[ -z $lib ]] || add_library "$lib"
    done <<< "$(sed -n 's/.*(NEEDED).*\[\([^]]*\)\].*/\1/p' <<< "$dynamic")"
done

# Attribute the sysroot runtime files to the pinned RPMs and retain notices.
printf 'rpm\tsha256\turl\n' > "$stage/provenance/centos7/packages.tsv"
while IFS=$'\t' read -r rpm sha url destination; do
    [[ $destination == sysroot ]] || continue
    case $rpm in *-devel-*) continue ;; lib*|xkeyboard-config-*) ;; *) continue ;; esac
    rpm2cpio "$cache/rpms/$rpm" | cpio -it --quiet > "$work/rpm.list"
    used=0
    for file in "${!rpm_inputs[@]}"; do
        path=${rpm_inputs[$file]}
        if grep -Fxq -e "./$path" -e "$path" "$work/rpm.list"; then
            record "$stage/$file" "sysroot/$path" "$rpm"
            unset 'rpm_inputs[$file]'
            used=1
        fi
    done
    if (( used )); then
        printf '%s\t%s\t%s\n' "$rpm" "$sha" "$url" >> "$stage/provenance/centos7/packages.tsv"
        while IFS= read -r path; do
            path=${path#./}
            case $path in usr/share/doc/*|usr/share/licenses/*) ;; *) continue ;; esac
            [[ -f $sysroot/$path ]] || continue
            install -Dm 0644 -- "$sysroot/$path" "$stage/licenses/centos7/$rpm/$path"
        done < "$work/rpm.list"
    fi
    (( ${#rpm_inputs[@]} )) || break
done < "$base/rpms.lock"
(( ${#rpm_inputs[@]} == 0 )) || fail "unattributed CentOS paths: ${rpm_inputs[*]}"
printf '%s\t%s\t%s\n' "$locale_rpm" "$locale_sha" "$locale_url" >> "$stage/provenance/centos7/packages.tsv"

CENTOS7_CACHE=$cache bash "$base/browser.sh" "$stage"
CENTOS7_CACHE=$cache bash "$base/browser-runtime.sh" "$stage"

{ head -n 1 "$sources"; tail -n +2 "$sources" | sort; } > "$work/sources.tsv"
mv -- "$work/sources.tsv" "$sources"
CENTOS7_CACHE=$cache bash "$base/verify.sh" "$stage"
tar --sort=name --format=gnu --mtime="@$source_mtime" --owner=0 --group=0 --numeric-owner \
    --mode='u+rwX,go+rX,go-w,u-s,g-s,o-t' -C "$work" -cf - "$bundle_dir" | gzip -n -1 > "$work/$archive"
(cd -- "$work"; sha256sum -- "$archive" > "$archive.sha256")
mv -fT -- "$work/$archive" "$out/$archive"
mv -fT -- "$work/$archive.sha256" "$out/$archive.sha256"
printf '%s\n' "dist/$archive" "dist/$archive.sha256"
