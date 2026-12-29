#!/usr/bin/env bash
# Run from the repository root: bash tools/centos7/verify.sh "$staging_root"
# The launcher and ELF search contract below is the CentOS 7 bundle's, not ldd's.
set -euo pipefail
export LC_ALL=C
unset CDPATH TAR_OPTIONS GZIP

fail() { printf 'verify.sh: %s\n' "$*" >&2; exit 1; }
[[ $# == 1 && $1 == /* && ${CENTOS7_CACHE-} == /* ]] ||
    fail 'usage: CENTOS7_CACHE=/absolute/cache bash tools/centos7/verify.sh /absolute/staging-root'
base=$(dirname -- "$(realpath -e -- "$0")")
stage=$(realpath -e -- "$1")
sysroot=$(realpath -e -- "$CENTOS7_CACHE/sysroot")
browser=$stage/browser
engine=$browser/engine
runtime=$browser/runtime
view=$runtime/engine
[[ $stage != / && $sysroot != / && $stage != "$sysroot" && $stage != "$sysroot/"* && $sysroot != "$stage/"* ]] ||
    fail 'staging and sysroot must be separate trees'
[[ $stage != *:* ]] || fail 'bundle path cannot contain a colon'
locale=$stage/share/X11/locale
[[ -d $locale && ! -L $locale ]] || fail 'missing bundle directory: share/X11/locale'
[[ -z $(find "$locale" ! -type d ! -type f -print -quit) ]] ||
    fail 'bundled X11 locale data must contain only regular files and directories'
# Hash the pinned RPM payload after adding the C.utf8 alias and relocating Compose includes.
digest=$(cd -- "$locale" && find . -type f -print0 | sort -z | xargs -0 sha256sum | sha256sum)
[[ ${digest%% *} == 4f101530c3b3616191e6e7b9d48fabd6f0387dc5f845eaf3272de165c616d947 ]] ||
    fail 'bundled X11 locale data does not match the pinned payload'
for script in run.csh run-fast.csh run-safe.csh diagnose.csh bin/launch.sh bin/with-xdg-runtime.sh browser/ABHost; do
    [[ -f $stage/$script && -x $stage/$script && ! -L $stage/$script ]] ||
        fail "missing executable bundle script: $script"
done
for file in diagnose.sh README.md; do
    [[ -f $stage/$file && -r $stage/$file && ! -L $stage/$file ]] ||
        fail "missing readable bundle file: $file"
done

work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
: > "$work/records"

# Paths must stay inside their root even when the bundle is renamed or moved.
within() {
    local part depth=0
    local -a parts
    IFS=/ read -r -a parts <<< "$1"
    for part in "${parts[@]}"; do
        case $part in
            ''|.) ;;
            ..) depth=$((depth - 1)); (( depth >= 0 )) || return 1 ;;
            *) depth=$((depth + 1)) ;;
        esac
    done
}

# Reject broken/escaping links anywhere, not just among resolved dependencies.
find "$stage" -type l -print0 > "$work/links"
while IFS= read -r -d '' path; do
    target=$(readlink -- "$path")
    link_root=$stage
    case $path in
        "$engine/"*) link_root=$engine ;;
        "$runtime/"*) link_root=$runtime ;;
        "$browser/"*) link_root=$browser ;;
    esac
    rel=${path#"$link_root/"}
    parent=.
    [[ $rel != */* ]] || parent=${rel%/*}
    [[ $target != /* ]] && within "$parent/$target" || fail "non-relocatable symlink: $path -> $target"
    resolved=$(realpath -e -- "$path") || fail "broken symlink: $path"
    [[ $resolved == "$link_root" || $resolved == "$link_root/"* ]] || fail "escaping symlink: $path -> $resolved"
    [[ $link_root != "$stage" || ( $resolved != "$browser" && $resolved != "$browser/"* ) ]] ||
        fail "non-browser symlink enters private musl tree: $path"
done < "$work/links"

for dir in bin lib icd layers browser browser/engine browser/runtime browser/runtime/engine browser/runtime/lib; do
    [[ -d $stage/$dir && ! -L $stage/$dir ]] || fail "missing bundle directory: $dir"
done
[[ -z $(find "$stage/layers" -mindepth 1 -print -quit) ]] || fail 'Vulkan layer directory is not empty'
for line in \
    'unset LD_LIBRARY_PATH LD_PRELOAD LD_AUDIT' \
    'unset VK_ADD_DRIVER_FILES VK_LOADER_DRIVERS_SELECT VK_LOADER_DRIVERS_DISABLE' \
    'export STENCIL_DISPLAY_SERVER=x11 STENCIL_GPU_API=vulkan STENCIL_GPU=cpu' \
    'export STENCIL_WEBKIT=agent STENCIL_WEBKIT_REQUIRE_AGENT=1' \
    'export STENCIL_WEBKIT_DIR="$root/browser"' \
    'export VK_DRIVER_FILES="$root/icd/lvp_icd.json" VK_ICD_FILENAMES="$root/icd/lvp_icd.json"' \
    'export XKB_CONFIG_ROOT="$root/share/X11/xkb" XLOCALEDIR="$root/share/X11/locale"' \
    'export XDG_DATA_DIRS="$root/share:${XDG_DATA_DIRS:-/usr/local/share:/usr/share}"' \
    "export VK_LAYER_PATH=\"\$root/layers\" VK_IMPLICIT_LAYER_PATH=\"\$root/layers\" VK_LOADER_LAYERS_DISABLE='*'"; do
    grep -Fxq -- "$line" "$stage/bin/launch.sh" || fail "launcher isolation contract missing: $line"
done
# Check the staged bytes against dpkg's package metadata, independently of
# the SHA-256 inventory generated from staging. No host font lookup is needed.
verify_font() {
    local package=$1 font=$2 metadata checksums input output expected digest
    metadata=$(dpkg-query -W -f='${binary:Package}\t${Version}\t${Architecture}\t${source:Package}\t${source:Version}' "$package")
    grep -Fxq -- "$metadata" "$stage/provenance/noarch-data.tsv" ||
        fail "missing or incorrect package provenance: $package"
    checksums=$(dpkg-query --control-show "$package" md5sums)
    for input in "$font" "/usr/share/doc/$package/copyright"; do
        output=share/fonts/${font##*/}
        if [[ $input != "$font" ]]; then output=licenses/$package/copyright; fi
        [[ -s $stage/$output && -f $stage/$output && ! -L $stage/$output ]] ||
            fail "missing regular font payload: $output"
        expected=$(awk -v path="${input#/}" '$2 == path {print $1}' <<< "$checksums")
        digest=$(md5sum < "$stage/$output")
        [[ ${digest%% *} == "$expected" ]] || fail "$output differs from $package"
        digest=$(sha256sum < "$stage/$output")
        grep -Fxq -- "$output"$'\t'"$input"$'\t'"${digest%% *}"$'\t'"$package (provenance/noarch-data.tsv)" "$stage/SOURCES.tsv" ||
            fail "incorrect source or SHA-256 for $output"
    done
}
verify_font fonts-dejavu-core /usr/share/fonts/truetype/dejavu/DejaVuSans.ttf
verify_font fonts-noto-cjk /usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc

jq -e '.ICD.library_path == "../lib/libvulkan_lvp.so"' "$stage/icd/lvp_icd.json" >/dev/null ||
    fail 'ICD must name the staged Lavapipe library relative to its manifest'

glibc() {
    case $1 in
        ld-linux-x86-64.so.2|libc.so.6|libm.so.6|libpthread.so.0|libdl.so.2|librt.so.1|libresolv.so.2|libutil.so.1|libanl.so.1|libnsl.so.1|libcrypt.so.1|libBrokenLocale.so.1|libthread_db.so.1|libnss_*.so.2) return 0 ;;
        *) return 1 ;;
    esac
}

entry=$stage/bin/tern
interpreter=/lib64/ld-linux-x86-64.so.2
declare -A queued=()
queue=()
add() {
    [[ -z ${queued[$1]-} ]] || return 0
    queued[$1]=1
    queue+=("$1")
}

# Print the exact file selected, never searching the audit host or ld.so.cache.
provider() {
    local name=$1 private=$2 path canonical
    [[ $name =~ ^[A-Za-z0-9_.+-]+\.so(\.[A-Za-z0-9_.+-]+)?$ ]] || fail "unsafe SONAME: $name"
    if glibc "$name"; then
        [[ ! -e $stage/lib/$name && ! -L $stage/lib/$name ]] || fail "bundled glibc: $name"
        for path in "$sysroot/lib64/$name" "$sysroot/usr/lib64/$name"; do
            [[ -e $path || -L $path ]] || continue
            canonical=$(realpath -e -- "$path") || fail "broken sysroot provider: $path"
            [[ $canonical == "$sysroot/"* && -f $canonical ]] || fail "provider escapes sysroot: $path"
            printf '%s\n' "$canonical"
            return
        done
        fail "not in the CentOS 7 sysroot: $name"
    fi
    [[ $private == yes && -f $stage/lib/$name ]] || fail "not reachable in the bundle lib directory: $name"
    canonical=$(realpath -e -- "$stage/lib/$name")
    [[ ${canonical%/*} == "$stage/lib" ]] || fail "provider leaves the private lib directory: $name"
    printf '%s\n' "$canonical"
}

[[ -x $entry && ! -L $entry ]] || fail 'missing bin/tern executable'
loader=$(provider "${interpreter##*/}" no)
[[ -f $sysroot$interpreter && $(realpath -e -- "$sysroot$interpreter") == "$loader" ]] || fail "missing CentOS 7 interpreter: $interpreter"
add "$entry"
add "$loader"
printf 'DSO\t%s\n' "$loader" >> "$work/records"
musl_files=()
find "$stage" -type f -print0 > "$work/files"
while IFS= read -r -d '' path; do
    # The signed originals are compared byte-for-byte below. Only the
    # runtime view participates in loading.
    [[ $path != "$engine/"* ]] || continue
    [[ $(od -An -N4 -tx1 -- "$path") == ' 7f 45 4c 46' ]] || continue
    case $path in
        "$runtime/"*) musl_files+=("$path") ;;
        "$browser/"*) fail "unexpected ELF in browser root: $path" ;;
        *) add "$path" ;;
    esac
done < "$work/files"

# Known dlopen roots of the tested X11/Vulkan route, not visible in DT_NEEDED.
for name in libvulkan.so.1 libvulkan_lvp.so libxcb.so.1 libX11.so.6 libxkbcommon.so.0 libxkbcommon-x11.so.0; do
    path=$(provider "$name" yes)
    add "$path"
    printf 'DSO\t%s\n' "$path" >> "$work/records"
    printf 'DLOPEN %s -> %s\n' "$name" "${path#"$stage/"}"
done

# Normalize readelf rows before checking provider versions. GNU IFUNC may be
# displayed as '<OS specific>: 10', so Type is not always a single field.
elf_rows() {
    awk '
        /^[[:space:]]*(Class:|Data:|Machine:|Type:)/ { sub(/^[[:space:]]+/, ""); print; next }
        /\[Requesting program interpreter: / { sub(/^.*interpreter: /, ""); sub(/]$/, ""); print "INTERP: " $0 }
        $1 == "DYNAMIC" { print "DYNAMIC:" }
        $2 == "(FLAGS_1)" && /(^|[[:space:]])PIE([[:space:]]|$)/ { print "PIE:" }
        /\((NEEDED|RPATH|RUNPATH|SONAME)\)/ {
            key=$2; gsub(/[()]/, "", key); sub(/^[^[]*\[/, ""); sub(/]$/, ""); print key ": " $0
        }
        /\((AUDIT|DEPAUDIT|FILTER|AUXILIARY)\)/ || /\(FLAGS_1\).*NODEFLIB/ { print "UNSUPPORTED: " $0 }
        /\(RELR\)/ { print "RELR: " $0 }
        /^Version definition section/ { section="def"; next }
        /^Version needs section/ { section="need"; next }
        /^Version symbols section/ { section=""; next }
        section=="def" && /Name:/ { for(i=1;i<NF;i++) if($i=="Name:") print "DEF: " $(i+1) }
        section=="need" && /File:/ { for(i=1;i<NF;i++) if($i=="File:") library=$(i+1) }
        section=="need" && /Name:/ {
            for(i=1;i<NF;i++) { if($i=="Name:") ver=$(i+1); if($i=="Version:") idx=$(i+1) }
            print "VER: " library " " ver " " idx
        }
        $1 ~ /^[0-9]+:$/ && $2 ~ /^[0-9a-f]+$/ {
            i=5
            if ($4 ~ /^</) { while (i<=NF && $(i-1) !~ />:$/) i++; i++ }
            bind=$i; vis=$(i+1); ndx=$(i+2); symbol=$(i+3); idx=$(i+4)
            if (!index(symbol,"@")) next
            sub(/@@/,"@",symbol)
            if (ndx=="UND" && bind!="WEAK") { gsub(/[()]/,"",idx); print "IMPORT: " symbol " " idx }
            else if (ndx!="UND" && bind ~ /^(GLOBAL|WEAK|UNIQUE|GNU_UNIQUE)$/ && vis ~ /^(DEFAULT|PROTECTED)$/) print "EXPORT: " symbol
        }
    '
}

split_elf_row() {
    key=${1%%:*}
    value=${1#*:}
    value=${value#"${value%%[![:space:]]*}"}
}

search_path() {
    local owner=$1 fragment origin origin_rel rel
    local -a fragments
    [[ -n $2 && $2 != :* && $2 != *: && $2 != *::* ]] || fail "empty search component: $owner: $2"
    IFS=: read -r -a fragments <<< "$2"
    origin=${owner%/*}
    origin_rel=${origin#"$stage"}
    for fragment in "${fragments[@]}"; do
        case $fragment in
            '$ORIGIN'|'${ORIGIN}') rel=.;;
            '$ORIGIN/'*|'${ORIGIN}/'*) rel=${fragment#*/};;
            *) fail "non-relocatable search path: $owner: $fragment";;
        esac
        [[ $rel != *'$'* ]] && within "${origin_rel#/}/$rel" && [[ $(realpath -e -- "$origin/$rel") == "$stage/lib" ]] ||
            fail "search path must resolve to bundle lib/: $owner: $fragment"
    done
}

for ((i=0; i<${#queue[@]}; i++)); do
    path=${queue[i]}
    [[ $path != *$'\t'* && $path != *$'\n'* ]] || fail "unsupported ELF filename: $path"
    readelf -WhldV --dyn-syms -- "$path" | elf_rows > "$work/elf"
    class= data= machine= kind= interp= soname= rpath= runpath= has_rpath=no has_runpath=no
    needed=()
    while IFS= read -r row; do
        split_elf_row "$row"
        case $key in
            Class) class=$value;; Data) data=$value;; Machine) machine=$value;; Type) kind=${value%% *};;
            INTERP) interp=$value;; NEEDED) needed+=("$value");; SONAME) soname=$value;;
            RPATH) rpath=$value; has_rpath=yes;; RUNPATH) runpath=$value; has_runpath=yes;;
            RELR|UNSUPPORTED) fail "$path: $value";;
            DEF|VER|IMPORT|EXPORT) printf '%s\t%s\t%s\n' "$key" "$path" "$value" >> "$work/records";;
        esac
    done < "$work/elf"
    [[ $class == ELF64 && $data == *'little endian' && $machine == 'Advanced Micro Devices X86-64' ]] ||
        fail "expected little-endian x86-64 ELF: $path"
    [[ -z $interp || $interp == "$interpreter" ]] || fail "unexpected interpreter: $path: $interp"
    printf 'TYPE\t%s\t%s\n' "$path" "$kind" >> "$work/records"
    private=no
    if [[ $path == "$stage/"* ]]; then
        if glibc "${path##*/}" || glibc "$soname"; then fail "bundled glibc: $path"; fi
        if [[ $has_rpath == yes ]]; then search_path "$path" "$rpath"; fi
        if [[ $has_runpath == yes ]]; then search_path "$path" "$runpath"; fi
        if [[ $path == "$entry" ]]; then
            [[ $kind == EXEC || $kind == DYN ]] && [[ $interp == "$interpreter" && $has_runpath == no && $rpath == '$ORIGIN/../lib' ]] ||
                fail 'bin/tern must use the CentOS interpreter and transitive $ORIGIN/../lib DT_RPATH'
        fi
        # With the entry RPATH above, the only private directory is lib/.
        # A requester with RUNPATH uses its own checked lib/ instead.
        private=yes
        printf 'BUNDLE\t%s\n' "$path" >> "$work/records"
        printf 'ELF %s (x86-64)\n' "${path#"$stage/"}"
    fi
    for name in "${needed[@]}"; do
        dep=$(provider "$name" "$private") || fail "required by $path"
        add "$dep"
        printf 'DSO\t%s\n' "$dep" >> "$work/records"
        printf 'NEEDED %s: %s -> %s\n' "${path#"$stage/"}" "$name" "$dep"
        printf 'EDGE\t%s\t%s\t%s\n' "$path" "$name" "$dep" >> "$work/records"
    done
done

# Check both the version node and the exact exported name@version. This covers
# GLIBCXX/CXXABI/GCC and other namespaces without assuming a host C++ ABI.
awk -F '\t' '
    $1=="BUNDLE" { bundled[$2]=1 }
    $1=="TYPE" { type[$2]=$3 }
    $1=="DSO" { dsos[$2]=1 }
    $1=="EDGE" { provider[$2,$3]=$4 }
    $1=="DEF" { def[$2,$3]=1 }
    $1=="EXPORT" { exported[$2,$3]=1 }
    $1=="VER" { split($3,a," "); lib[$2,a[3]]=a[1]; ver[$2,a[3]]=a[2] }
    $1=="IMPORT" { split($3,a," "); imports[$2,a[1],a[2]]=1 }
    function error(msg) { print "verify.sh: " msg > "/dev/stderr"; failed=1 }
    END {
        for (obj in dsos) if (type[obj]!="DYN") error(obj ": expected a shared ELF object")
        for (key in ver) {
            split(key,k,SUBSEP); obj=k[1]; name=lib[key]; v=ver[key]; dep=provider[obj,name]
            if (obj in bundled && v ~ /^GLIBC_/) {
                split(substr(v,7),n,".")
                if (v !~ /^GLIBC_[0-9]+\.[0-9]+(\.[0-9]+)?$/ || n[1]+0>2 || (n[1]+0==2 && (n[2]+0>17 || (n[2]+0==17 && n[3]+0>0))))
                    error(obj ": " name " requires " v " (maximum GLIBC_2.17)")
            }
            if (!dep || !((dep,v) in def)) error(obj ": " name " does not provide " v)
        }
        for (key in imports) {
            split(key,k,SUBSEP); obj=k[1]; sym=k[2]; idx=k[3]; name=lib[obj,idx]; dep=provider[obj,name]
            if (!dep || !((dep,sym) in exported)) error(obj ": " sym " not exported by " (dep ? dep : "its versioned dependency"))
        }
        exit failed
    }
' "$work/records"

# Compare the actual engine tree, including resources and link targets, against
# the pinned, authenticated input. Do not trust a digest made from staging.
archive=$(bash "$base/browser.sh" --verify-archive)
mkdir -- "$work/engine"
tar -xzf "$archive" --strip-components=1 --no-same-owner --no-same-permissions -C "$work/engine"
[[ -z $(find "$browser" ! -type d ! -type f ! -type l -print -quit) ]] ||
    fail 'browser must contain only regular files, directories and symlinks'
diff -qr --no-dereference -- "$work/engine" "$engine" || fail 'staged browser engine differs from the signed release'
bash "$base/browser-runtime.sh" --verify-stage "$stage"

# Every browser entry invokes the loader beside the runtime ABHost with an
# explicit --library-path. The vendor PT_INTERP tag does not name a host input.
musl_interp=/lib/ld-musl-x86_64.so.1
musl_lib=$runtime/lib
musl_loader=$view/${musl_interp##*/}
loader_link=$musl_lib/${musl_interp##*/}
[[ -f $musl_loader && -x $musl_loader && ! -L $musl_loader &&
   -L $loader_link && $(realpath -e -- "$loader_link") == "$musl_loader" ]] ||
    fail 'private musl loader must be executable beside runtime ABHost and linked from runtime/lib'
engine_exec=("$view/ABHost" "$view/ABWebProcess.elf" "$view/ABNetworkProcess.elf"
             "$view/lib/gstreamer-1.0/gst-plugin-scanner.elf")
declare -A musl_interpreter=() musl_dso_soname=()
: > "$work/musl-edges"
for path in "${musl_files[@]}"; do
    [[ $path != *$'\t'* && $path != *$'\n'* ]] || fail "unsupported ELF filename: $path"
    readelf -WhldV -- "$path" | elf_rows > "$work/elf"
    class= data= machine= kind= interp= soname= rpath= runpath= has_rpath=no has_runpath=no
    dynamic=no pie=no
    needed=()
    while IFS= read -r row; do
        split_elf_row "$row"
        case $key in
            Class) class=$value ;;
            Data) data=$value ;;
            Machine) machine=$value ;;
            Type) kind=${value%% *} ;;
            INTERP) interp=$value ;;
            DYNAMIC) dynamic=yes ;;
            PIE) pie=yes ;;
            NEEDED) needed+=("$value") ;;
            SONAME) soname=$value ;;
            RPATH) rpath=$value; has_rpath=yes ;;
            RUNPATH) runpath=$value; has_runpath=yes ;;
            VER)
                read -r _ version _ <<< "$value"
                [[ $version != GLIBC_* ]] || fail "glibc symbol requirement in private musl tree: $path: $value"
                ;;
            RELR) ;; # The pinned musl 1.2.5 loader handles packed relative relocations.
            UNSUPPORTED) fail "$path: $value" ;;
        esac
    done < "$work/elf"
    [[ $class == ELF64 && $data == *'little endian' && $machine == 'Advanced Micro Devices X86-64' ]] ||
        fail "expected little-endian x86-64 ELF: $path"
    [[ $kind == DYN || $kind == EXEC ]] || fail "expected executable or shared ELF: $path"
    [[ -z $interp || $interp == "$musl_interp" ]] || fail "unexpected interpreter: $path: $interp"
    if glibc "${path##*/}" || glibc "$soname"; then fail "glibc in private musl tree: $path"; fi
    musl_interpreter[$path]=$interp
    if [[ $kind == DYN && $dynamic == yes && $pie == no ]]; then
        musl_dso_soname[$path]=$soname
    fi

    elf_root=$runtime
    [[ $path != "$view/"* ]] || elf_root=$view
    origin=${path%/*}
    search=("$musl_lib")
    # The explicit library path comes before $ORIGIN paths. Inspect both
    # tags if present, even though RUNPATH wins.
    for tag in RPATH RUNPATH; do
        if [[ $tag == RPATH ]]; then
            [[ $has_rpath == yes ]] || continue
            paths=$rpath
        else
            [[ $has_runpath == yes ]] || continue
            paths=$runpath
        fi
        [[ -n $paths && $paths != :* && $paths != *: && $paths != *::* ]] ||
            fail "empty search component: $path: $paths"
        IFS=: read -r -a fragments <<< "$paths"
        search=("$musl_lib")
        for fragment in "${fragments[@]}"; do
            case $fragment in
                '$ORIGIN'|'${ORIGIN}') rel=. ;;
                '$ORIGIN/'*|'${ORIGIN}/'*) rel=${fragment#*/} ;;
                *) fail "non-relocatable musl search path: $path: $fragment" ;;
            esac
            [[ $rel != *'$'* ]] && within "${origin#"$elf_root"}/$rel" ||
                fail "search path escapes its private tree: $path: $fragment"
            dir=$(realpath -e -- "$origin/$rel") || fail "missing search directory: $path: $fragment"
            [[ -d $dir && ( $dir == "$elf_root" || $dir == "$elf_root/"* ) ]] ||
                fail "search path escapes its private tree: $path: $fragment"
            search+=("$dir")
        done
    done
    for name in "${needed[@]}"; do
        [[ $name =~ ^[A-Za-z0-9_.+-]+\.so(\.[A-Za-z0-9_.+-]+)?$ ]] && ! glibc "$name" ||
            fail "unsafe or glibc dependency: $path: $name"
        # musl resolves its own libc SONAMEs to the already loaded interpreter.
        case $name in
            libc.so|libc.musl-x86_64.so.1|ld-musl-x86_64.so.1) dep=$musl_loader ;;
            *)
                dep=
                for dir in "${search[@]}"; do
                    [[ -e $dir/$name ]] || continue
                    dep=$(realpath -e -- "$dir/$name")
                    [[ -f $dep && ${dep%/*} == "$dir" ]] ||
                        fail "musl dependency does not resolve in its selected directory: $path: $name"
                    break
                done
                [[ -n $dep ]] || fail "missing private musl dependency: $path: $name"
                ;;
        esac
        printf '%s\t%s\t%s\n' "$path" "$name" "$dep" >> "$work/musl-edges"
    done
done
[[ ${musl_dso_soname[$musl_loader]+yes} == yes && -z ${musl_interpreter[$musl_loader]} ]] ||
    fail 'invalid private musl loader ELF'
for path in "${engine_exec[@]}"; do
    [[ -f $path && -x $path && ! -L $path && ${musl_interpreter[$path]-} == "$musl_interp" ]] ||
        fail "missing runtime engine executable or unexpected interpreter tag: $path"
done
while IFS=$'\t' read -r path name dep; do
    [[ ${musl_dso_soname[$dep]+yes} == yes ]] ||
        fail "musl dependency is not a shared ELF: $path: $name -> $dep"
    # A DSO can also have an interpreter. In that case require a matching
    # SONAME so an older PIE without DF_1_PIE is not taken for a library.
    [[ -z ${musl_interpreter[$dep]} || ${musl_dso_soname[$dep]} == "$name" ]] ||
        fail "interpreted musl dependency has no matching SONAME: $path: $name -> $dep"
done < "$work/musl-edges"
printf '%s\n' 'PASS: offline CentOS 7 glibc 2.17 and private musl ELF dependencies, relocation and browser integrity (not runtime or kernel compatibility).'
