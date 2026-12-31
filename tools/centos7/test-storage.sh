#!/bin/bash
# Run with bash as root on a Linux test host with mount and UTS namespaces.
# Only the harness needs privileges. The packaged launcher runs as nobody.
set -euo pipefail
export CENTOS7_CACHE=${CENTOS7_CACHE:-$HOME/centos7-compat/tern-cache}
src=$(cd -- "$(dirname -- "$0")" && pwd -P)
jail=$(mktemp -d /var/tmp/tern-storage.XXXXXXXX)
trap 'rmdir -- "$jail"' EXIT
unshare --mount --uts --propagation private /bin/bash -seu -- "$src" "$jail" "${1-}" <<'HARNESS'
src=$1
jail=$2
umask 022
mount -t tmpfs -o mode=755,nosuid,nodev tmpfs "$jail"
cd "$jail"
# No host /home, /tmp, /local, /dev/shm or OMP files in the launcher's tree.
for dir in usr bin sbin lib lib64; do
    [[ -d /$dir ]] || continue
    mkdir "$dir"
    mount --bind "/$dir" "$dir"
    mount -o remount,bind,ro "$dir"
done
mkdir -p dev/shm etc tmp local tmpdata home capture proc 'install path' 'bundle path/bin'
mount -t proc -o nosuid,nodev,noexec proc proc
touch dev/null
mount --bind /dev/null dev/null
printf '%s\n' 0123456789abcdef0123456789abcdef >etc/machine-id
mount -t tmpfs -o mode=1777,nosuid,nodev,noexec,size=1m tmpfs dev/shm
uid=65534
chown "$uid" home capture tmp local tmpdata
cp "$src/with-xdg-runtime.sh" 'bundle path/bin/'
browser='bundle path/browser'
mkdir -p "$browser/runtime/"{engine,etc}
cp "$src/browser-host.sh" "$browser/ABHost"
touch "$browser/runtime/etc/ld-musl-x86_64.path"
# Inspect the final environment after the browser wrapper's clean-room exec.
cat >"$browser/runtime/engine/ld-musl-x86_64.so.1" <<'LOADER'
#!/bin/sh
set -eu
[ "${EXPECT+x}" != x ]
[ "${OMP_CONFIG_ROOT+x}" != x ]
[ "$5" = --data-dir ]
[ "$6" = "$(cat /capture/profile)" ]
for name in XDG_CONFIG_HOME XDG_STATE_HOME XDG_DATA_HOME XDG_CACHE_HOME XDG_RUNTIME_DIR TMPDIR STENCIL_WEBKIT_IPC_DIR; do
    [ "$(printenv "$name")" = "$(cat "/capture/$name")" ]
done
LOADER
ln -s ld-musl-x86_64.so.1 "$browser/runtime/engine/ABHost"
chmod 755 "$browser/ABHost" "$browser/runtime/engine/ld-musl-x86_64.so.1"
cat >'bundle path/bin/tern' <<'PROBE'
#!/bin/sh
set -eu
root=${0%/bin/tern}
if [ -n "${EXPECTED_LAUNCHER-}" ]; then
    [ "$(readlink "$TERN_CENTOS7_BIN/tern")" = "$EXPECTED_LAUNCHER" ]
else
    [ "$TERN_CENTOS7_BIN/tern" -ef '/install path/tern' ]
fi
[ "$VK_LOADER_LAYERS_DISABLE" = '*' ]
[ "$STENCIL_DISPLAY_SERVER:$STENCIL_GPU_API:$STENCIL_GPU" = x11:vulkan:cpu ]
[ "$TERN_CENTOS7_DATA_DIRS" = /usr/local/share:/usr/share ]
[ "$STENCIL_WEBKIT:$STENCIL_WEBKIT_REQUIRE_AGENT" = agent:1 ]
export STENCIL_WEBKIT_DIR="$root/browser"
[ ! -e /proc/self/fd/3 ]
if [ "$1" = --version ]; then
    cat "$root/version"
    exit 0
fi
if [ "$1" = restart ]; then
    printf '%s\n' "$TERN_CENTOS7_RUNTIME"
    exit 0
fi
# Record arrival before assertions so an assertion failure cannot pass a rejection case.
touch /capture/started
[ "$#" = 1 ] && [ "$1" = 'argument with spaces' ] || exit 2
[ "$HOME" = /home ] || exit 2
[ "$TERN_DETACHED" = 1 ] || exit 2
if [ -z "${OMP_CONFIG_ROOT-}" ]; then
    [ "${TERN_CENTOS7_ROOT+x}" != x ] || exit 2
    [ "$XDG_RUNTIME_DIR" = /home/runtime ] || exit 2
    [ "$TMPDIR" = /home ] || exit 2
    [ "$TERN_CONFIG_DIR" = /home/config ] || exit 2
    case $TERN_CENTOS7_RUNTIME in /dev/shm/tern-65534-?*) exit 0 ;; *) exit 2 ;; esac
fi
set -x
root=$OMP_CONFIG_ROOT/tern
key=${TERN_CENTOS7_RUNTIME##*/}
case $key in ''|.|..) exit 2 ;; esac
case $EXPECT in
    shm) fast=/dev/shm/tern-65534 ;;
    disk) fast=$root/hosts/$key/volatile ;;
    *) exit 2 ;;
esac
[ "$TERN_CENTOS7_ROOT" = "$root" ]
[ "$TERN_CENTOS7_RUNTIME" = "$fast/run/$key" ]
[ "$XDG_RUNTIME_DIR" = "$TERN_CENTOS7_RUNTIME" ]
[ "$TERN_CONFIG_DIR" = "$root/config" ]
[ "$XDG_CONFIG_HOME" = "$root/config" ]
[ "$XDG_STATE_HOME" = "$root/state" ]
[ "$XDG_DATA_HOME" = "$root/data" ]
[ "$XDG_CACHE_HOME" = "$fast/cache/$key" ]
[ "$TMPDIR" = "$fast/tmp/$key" ]
[ "$TERN_LOG_DIR" = "$fast/logs/$key" ]
[ "$STENCIL_LOG_DIR" = "$TERN_LOG_DIR" ]
[ "$TERN_ERROR_LOG_DIR" = "$root/logs/$key" ]
[ "$STENCIL_ERROR_LOG_DIR" = "$TERN_ERROR_LOG_DIR" ]
[ "$STENCIL_WEBKIT_DATA_DIR" = "$root/browser/$key" ]
[ "${TERN_DAEMON_SOCKET+x}" != x ]
[ "$TERN_CENTOS7_ORIG_TERN_DAEMON_SOCKET" = /local/stale.sock ]
[ "$TERN_CENTOS7_ORIG_TMPDIR" = /home ]
[ "$TERN_CENTOS7_ORIG_TERN_CONFIG_DIR" = /home/config ]
[ "$TERN_CENTOS7_ORIG_XDG_RUNTIME_DIR" = /home/runtime ]
[ "$TERN_CENTOS7_ORIG_XDG_CACHE_HOME" = '' ]
[ "${TERN_CENTOS7_ORIG_XDG_STATE_HOME+x}" != x ]
for dir in "$root" "$TERN_CONFIG_DIR" "$XDG_STATE_HOME" "$XDG_DATA_HOME" \
    "$STENCIL_WEBKIT_DATA_DIR" "$TERN_ERROR_LOG_DIR" "$fast" "$XDG_RUNTIME_DIR" \
    "$TMPDIR" "$XDG_CACHE_HOME" "$TERN_LOG_DIR"; do
    [ ! -L "$dir" ]
    mode=700
    case $dir in
        "$root"|"$root"/*) if [ -g "$OMP_CONFIG_ROOT" ]; then mode=2700; fi ;;
    esac
    [ "$(stat -c %u:%a "$dir")" = "65534:$mode" ]
done
printf '%s\n' "$key" > /capture/key
export STENCIL_WEBKIT_IPC_DIR="$XDG_RUNTIME_DIR"
for name in XDG_CONFIG_HOME XDG_STATE_HOME XDG_DATA_HOME XDG_CACHE_HOME XDG_RUNTIME_DIR TMPDIR STENCIL_WEBKIT_IPC_DIR; do
    printenv "$name" > "/capture/$name"
done
printf '%s\n' "$STENCIL_WEBKIT_DATA_DIR/WebKitHost" > /capture/profile
exec "$STENCIL_WEBKIT_DIR/ABHost" --data-dir "$STENCIL_WEBKIT_DATA_DIR/WebKitHost"
PROBE
chmod 755 'bundle path/bin/'*
# Reproduce the ELF-to-shell handoff with fd 3 already at the payload.
# Replace the symlink's target after opening it, before launch.sh reads it.
cp "$src/launch.sh" launch.sh
echo pinned >'bundle path/version'
tar -C 'bundle path' -czf payload .
read -r sha _ < <(sha256sum payload)
for suffix in '' ' (deleted)'; do
    target="/capture/installed tern$suffix"
    ln -sf -- "$target" capture/alias
    for action in keep replace remove; do
        cp payload ".$target"
        env -i PATH=/usr/sbin:/usr/bin:/bin HOME=/home EXPECTED_LAUNCHER="$target" \
            XDG_CACHE_HOME="/capture/cache-$action$suffix" \
            chroot --userspec="$uid:$uid" --groups="$uid" . /bin/sh -ec '
                exec 3</capture/alias
                case $1 in
                    replace)
                        cp /bin/true /capture/new
                        mv -fT /capture/new "$EXPECTED_LAUNCHER" ;;
                    remove) rm "$EXPECTED_LAUNCHER" ;;
                esac
                exec /bin/sh /launch.sh "$2" --version
            ' sh "$action" "$sha" >capture/version
        [[ $(<capture/version) == pinned ]]
    done
done
if [[ $3 == --launcher-only ]]; then
    echo 'CentOS 7 launcher replacement checks passed'
    exit 0
fi
pack() {
    printf '%s\n' "$1" >'bundle path/version'
    bash "$src/wrap.sh" 'bundle path' 1 'install path/tern.new'
    mv -fT 'install path/tern.new' 'install path/tern'
}
pack first
profile='/tmpdata/shared profile'
mkdir -m 700 home/runtime
mkdir -m 755 ".$profile"
chown "$uid" home/runtime ".$profile"
printf 'existing OMP data\n' >".$profile/settings.json"
chown "$uid" ".$profile/settings.json"
chmod 640 ".$profile/settings.json"
launch() {
    local mode=$1
    shift
    rm -f capture/started capture/key
    env -i PATH=/usr/sbin:/usr/bin:/bin LANG=C.UTF-8 HOME=/home TMPDIR=/home \
        XDG_RUNTIME_DIR=/home/runtime XDG_CACHE_HOME= TERN_CONFIG_DIR=/home/config \
        TERN_CENTOS7_ORIG_XDG_STATE_HOME=stale TERN_DAEMON_SOCKET=/local/stale.sock \
        EXPECT="$mode" "$@" chroot --userspec="$uid:$uid" --groups="$uid" . \
        '/install path/tern' 'argument with spaces' 2>capture/log
}
accept() {
    launch "$@" || { cat capture/log >&2; exit 1; }
    [[ -f capture/started ]]
}
reject() {
    if launch shm "OMP_CONFIG_ROOT=$1" "${@:2}" || [[ -e capture/started ]]; then
        echo "Unsafe profile reached Tern: $1" >&2
        cat capture/log >&2
        exit 1
    fi
}
configured() { accept "$1" "OMP_CONFIG_ROOT=$profile"; }
fallback() {
    echo "Checking disk fallback: $1" >&2
    configured disk
    [[ $(cat capture/key) == "$key" ]]
}
hostname red-a
accept legacy
# The pane's original daemon, not its startup files' new XDG profile,
# must see the target of an in-pane restart.
pane_runtime() {
    env -i PATH=/usr/sbin:/usr/bin:/bin LANG=C.UTF-8 HOME=/home "$@" \
        chroot --userspec="$uid:$uid" --groups="$uid" . '/install path/tern' restart
}
original=$(pane_runtime)
changed=$(pane_runtime XDG_CONFIG_HOME=/home/other)
[[ $original != "$changed" ]]
[[ $(pane_runtime XDG_CONFIG_HOME=/home/other TERN_PANE_SOCKET="$original/daemon.sock") == "$original" ]]
[[ $(pane_runtime TERN_PANE_SOCKET="/dev/shm/tern-$uid-abc/../../home/daemon.sock") == "$original" ]]
version() {
    env -i PATH=/usr/sbin:/usr/bin:/bin LANG=C.UTF-8 HOME=/home OMP_CONFIG_ROOT="$profile" \
        chroot --userspec="$uid:$uid" --groups="$uid" . '/install path/tern' --version
}
pids=()
for i in {1..4}; do version >"capture/out$i" & pids+=("$!"); done
for pid in "${pids[@]}"; do wait "$pid"; done
for i in {1..4}; do [[ $(<"capture/out$i") == first ]]; done
bundles=.$profile/tern/bundles
first=$(stat -c %i "$bundles"/*/bin/tern)
configured shm
key=$(cat capture/key)
[[ $(stat -c %i "$bundles"/*/bin/tern) == "$first" ]]
printf 'saved settings\n' >".$profile/tern/config/settings.json"
pack second
cp 'install path/tern' good
truncate -s -1 'install path/tern'
if version 2>capture/log; then exit 1; fi
cp good 'install path/tern'
printf 'broken' | dd of='install path/tern' bs=1 seek=65536 conv=notrunc status=none
if version 2>capture/log; then exit 1; fi
[[ $(stat -c %i "$bundles"/*/bin/tern) == "$first" ]]
mv -fT good 'install path/tern'
[[ $(version) == second ]]
configured shm
[[ $(cat capture/key) == "$key" ]]
[[ $(<".$profile/tern/config/settings.json") == 'saved settings' ]]
[[ -z $(find "$bundles" -name '.install.*' -print -quit) ]]
hostname red-b
configured shm
[[ $(cat capture/key) != "$key" ]]
hostname red-a
accept shm 'OMP_CONFIG_ROOT=/tmpdata/other profile'
[[ $(cat capture/key) != "$key" ]]
reject ''
reject relative
reject /tmp/new
reject /local/new
reject /tmpdata/../tmp/new
ln -s /home tmpdata/home-link
ln -s /dev/shm tmpdata/shm-link
for path in /home /home/new /dev/shm /dev/shm/new /tmpdata/home-link/new /tmpdata/shm-link/new; do
    reject "$path"
    grep -q 'OMP_CONFIG_ROOT must be outside' capture/log
done
reject /home/new HOME=/tmpdata/home-link
grep -q 'OMP_CONFIG_ROOT must be outside' capture/log
[[ ! -e home/new && ! -e dev/shm/new && ! -e home/tern && ! -e dev/shm/tern ]]
mkdir homedata
chown "$uid" homedata
accept shm OMP_CONFIG_ROOT=/homedata/profile
ln -s /local tmpdata/escape
reject /tmpdata/escape/new
mkdir -m 700 tmpdata/foreign
reject /tmpdata/foreign
mkdir -m 500 tmpdata/locked
chown "$uid" tmpdata/locked
reject /tmpdata/locked
mkdir -m 700 tmpdata/planted
chown "$uid" tmpdata/planted
ln -s /home tmpdata/planted/tern
reject /tmpdata/planted
[[ -L tmpdata/planted/tern ]]
chmod 755 ".$profile/tern/config"
reject "$profile"
[[ $(stat -c %a ".$profile/tern/config") == 755 ]]
chmod 700 ".$profile/tern/config"
# A later parent must still be checked, even with a missing sibling.
mv ".$profile/tern/browser" ".$profile/tern/browser.saved"
ln -s /home ".$profile/tern/browser"
reject "$profile"
[[ ! -e home/$key ]]
rmdir ".$profile/tern/data"
reject "$profile"
[[ ! -e home/$key && -d ".$profile/tern/data" ]]
rm ".$profile/tern/browser"
mv ".$profile/tern/browser.saved" ".$profile/tern/browser"
chmod 755 ".$profile/tern/logs/$key"
reject "$profile"
grep -Fq -- "$profile/tern/logs/$key" capture/log
chmod 700 ".$profile/tern/logs/$key"
configured shm
# Shared NFS group inheritance must survive creation and subsequent launches.
shared=/tmpdata/group
mkdir ".$shared"
chown "$uid:$uid" ".$shared"
chmod 2770 ".$shared"
reject "$shared"
[[ $(stat -c %a ".$shared") == 2770 && ! -e ".$shared/tern" ]]
chmod 2750 ".$shared"
accept shm "OMP_CONFIG_ROOT=$shared"
accept shm "OMP_CONFIG_ROOT=$shared"
[[ $(stat -c %a ".$shared") == 2750 ]]
for mode in 2770 2755; do
    chmod "$mode" ".$shared/tern/config"
    reject "$shared"
    [[ $(stat -c %a ".$shared/tern/config") == "$mode" ]]
done
chmod 2700 ".$shared/tern/config"
accept shm "OMP_CONFIG_ROOT=$shared/new"
[[ $(stat -c %a ".$shared/new") == 2700 ]]
accept shm "OMP_CONFIG_ROOT=$shared/new"
fast=dev/shm/tern-$uid
# Reuse all existing fast directories: mkdir alone cannot detect ENOSPC.
# Nonzero input prevents sparse copies; check the mount, not the file size.
head -c 1048576 /dev/urandom >dev/shm/full
[[ $(stat -f -c %a dev/shm) == 0 ]] || { echo 'tmpfs still has free blocks' >&2; exit 1; }
fallback 'full /dev/shm with existing directories'
[[ -z $(find "$fast/tmp/$key" -name '.probe.*' -print -quit) ]]
rm dev/shm/full
configured shm
mv "$fast" dev/shm/saved
ln -s /home "$fast"
fallback 'symlink at fast root'
[[ -L $fast ]]
rm "$fast"
mkdir -m 700 "$fast"
fallback 'foreign-owned fast root'
[[ $(stat -c %u "$fast") == 0 ]]
rmdir "$fast"
mv dev/shm/saved "$fast"
check_create() {
    chroot --userspec="$uid:$uid" --groups="$uid" . /bin/sh -c ': >"$1"' sh "/$fast/tmp/$key/write-check"
}
check_create
rm "$fast/tmp/$key/write-check"
mount -o remount,ro dev/shm
if check_create 2>capture/readonly; then
    echo 'Launcher user can still create files on read-only /dev/shm' >&2
    exit 1
fi
fallback 'read-only /dev/shm with existing directories'
umount dev/shm
rmdir dev/shm
fallback 'missing /dev/shm'
accept disk "OMP_CONFIG_ROOT=$shared"
accept disk "OMP_CONFIG_ROOT=$shared"
[[ $(stat -c %u:%a ".$profile") == "$uid:755" ]]
[[ $(stat -c %u:%a ".$profile/settings.json") == "$uid:640" ]]
printf 'existing OMP data\n' | cmp - ".$profile/settings.json"
[[ -z $(find ".$profile" -mindepth 1 -maxdepth 1 ! -name settings.json ! -name tern -print -quit) ]]
[[ -z $(find tmp local -mindepth 1 -print -quit) ]]
[[ -z $(find home -mindepth 1 -path home/.cache/tern-centos7 -prune -o ! -path home/.cache ! -path home/runtime -print -quit) ]]
echo 'CentOS 7 launcher storage checks passed'
HARNESS
