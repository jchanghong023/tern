# Tern · CentOS 7.9 x86_64 专用定制版

This fork targets **CentOS 7.9 x86_64 only**. Ubuntu is the build host, not the deployment target. The upstream installers do not include this fork's offline bundle or its adaptations for older X11 servers.

## Build on Ubuntu

Use an existing Ubuntu 26.04 x86_64 development environment (WSL is fine) with the standard Tern tools, including `just` and `rustup` with Cargo on `PATH`. No Docker is needed. From the repository root:

```sh
just -f tools/centos7/justfile package-centos7
```

From `tools/centos7`, use `just package-centos7`. Both run from the repository root and take the version from the latest released heading in `app/tern/CHANGELOG.md`, without a `v` prefix. The recipe runs `setup.sh`, `driver.sh`, `mesa-deps.sh`, `mesa.sh`, `loader.sh`, `build.sh`, then `package.sh`, which runs `verify.sh` before publishing.

The first run needs network access for missing Ubuntu packages, build inputs and Cargo dependencies. If Ubuntu packages are missing, setup installs them when run as root; as a regular user it prints the apt command to run before retrying. `mesa.sh` builds the patched Lavapipe driver from pinned Mesa 25.0.5 source. It uses Ninja from setup and automatically caches missing host build tools such as Meson and Python Mako without installing them system-wide. Reruns reuse the compatibility cache (`$HOME/centos7-compat/tern-cache` by default; set `CENTOS7_CACHE` to override) and Cargo's build cache. Runs sharing a checkout or compatibility cache take turns.

Changes to `mesa-no-present.patch` invalidate the cached Mesa build automatically; there is no need to clear the compatibility cache. The archive records the patch digest in `provenance/mesa/mesa.provenance`.

The recipe writes `dist/tern-<version>-centos7-x86_64.tar.gz` and its `.tar.gz.sha256` sidecar. The archive has a single top-level directory named `tern-<version>-centos7-x86_64`. The `centos7` name and paths remain unchanged. The package check uses the CentOS 7 sysroot and enforces a GLIBC 2.17 ceiling; it is not a runtime compatibility check.

## Run offline from csh or tcsh

On CentOS 7.9 x86_64, use an ordinary account with a working X11 `DISPLAY` and the host's `tcsh` package (`/bin/csh` and `/bin/tcsh`) already available. Running the archive requires no root, SSH, network downloads or system installation. Copy both files to the same directory and substitute the version from your archive:

```csh
set bundle = tern-1.0.7-centos7-x86_64
sha256sum -c "${bundle}.tar.gz.sha256" && \
    tar -xzf "${bundle}.tar.gz" && \
    ./${bundle}/run.csh
```

The bundle loads private libraries and uses Mesa Lavapipe for CPU rendering. It uses the host's glibc and X11 display; it does not install system libraries. This is an unofficial build and does not auto-update.

The private `libxkbcommon` and `libxkbcommon-x11` 1.13.1 read the server's keyboard layout in batches, reducing waits on remote displays at startup and when the keyboard changes. No system upgrade is needed. The X11 compose and locale tables still come from the pinned CentOS 7 `libX11-common-1.6.7-5.el7_9.noarch.rpm`. Shared Compose rules use `%S` to resolve inside the bundle, not under the host's `/usr/share/X11/locale`; language-specific rules are preserved. The bundle aliases `C.utf8` to `en_US.UTF-8` so Compose and dead keys work with `LANG=C.utf8`. Library and RPM notices are under `licenses/driver/` and `licenses/centos7/`; the DejaVu fallback font is listed in `provenance/noarch-data.tsv`.

### Small home quotas and shared NFS storage

If OMP already uses `OMP_CONFIG_ROOT`, use the same login shell to start `run.csh`, `run-fast.csh` or `run-safe.csh`. Otherwise set it in `~/.cshrc` and start a new shell. Choose your own writable, persistent NFS directory, not a shared team directory:

```tcsh
setenv OMP_CONFIG_ROOT "/tmpdata/your-account/omp-data"
```

No other Tern variable is needed. Leave `OMP_OFFLINE` as configured for OMP. Use an absolute path outside your home, `/tmp`, `/local` and `/dev/shm`. The root must belong to you and must not be writable by your group or other users. An inherited setgid bit is fine, for example `2750` on the root and `2700` on private directories. Invalid or inaccessible roots stop startup instead of falling back to home. Tern creates its own private `tern/` tree, without moving OMP files or changing their permissions.

| Under `$OMP_CONFIG_ROOT/tern/` | Contents |
| --- | --- |
| `config/`, `state/`, `data/` | Shared preferences, themes, shortcuts and persistent application data, including file-backed credentials |
| `hosts/<key>/` | Sessions, window layout, scrollback, plugin data and the session lock for this host and profile |
| `browser/<key>/` | Browser profiles and website logins |
| `plugins/` | Shared plugin installations |
| `runtime/<key>/` | Managed tools for this host only. Use storage that allows execution |
| `logs/<key>/` | Errors and crash reports, even when regular logs cannot open |

Caches, regular logs, temporary files and communication sockets use `cache/`, `logs/`, `tmp/` and `run/` under `/dev/shm/tern-<UID>/`, each with a separate host/profile key. If shared memory is unavailable, these directories go under `hosts/<key>/volatile/` in the same persistent tree. Files there can outlive a reboot. Do not switch storage while Tern is running. Keep the machine ID, hostname and root path stable.

These paths apply to Tern, not commands you run in a terminal. Your shell still sees its usual home and environment. Changing `OMP_CONFIG_ROOT` selects another profile; it does not import previous settings or sessions. To revisit the old profile, quit Tern completely and start it with the original environment.

### Without OMP_CONFIG_ROOT

The launchers share settings but keep sessions, scrollback and window state separate by host and profile. The default daemon socket and lock live in a private `/dev/shm/tern-UID-…` directory, not on the shared drive. The matching `hosts/tern-UID-…` directory under `${XDG_STATE_HOME:-$HOME/.local/state}/tern` (or `TERN_CONFIG_DIR` when set) persists across reboots. Keep the hostname and machine ID stable. Set `TERN_DAEMON_SOCKET` only to deliberately select another socket.

**Upgrading from an older bundle:** the first launch starts a separate session. Existing snapshots are not deleted or imported automatically because they may belong to a different host. Save work and quit the old GUI normally first. To reopen old sessions, use the previous bundle on the original host; do not run it concurrently from another host sharing that home. Do not copy live sockets or locks.

### Chinese text and Windows clipboard

The archive includes Noto Sans CJK Regular for Chinese fallback, with its license in `licenses/fonts-noto-cjk/`. The launchers look for an installed UTF-8 character locale when the requested UTF-8 locale is missing or the session uses C, POSIX or a legacy Chinese encoding. They do not convert existing files. With `XMODIFIERS` unset, Tern looks for a running IBus XIM service; a configured input method or `@im=none` takes precedence.

For Chinese text, enable Unicode clipboard exchange in the X server. Tern prefers UTF-8, normalizes Windows line endings on paste and allows slow text transfers to progress in chunks. A bridge that supports only Latin-1 `STRING` cannot carry Chinese.

### Browser blocks

The bundle includes precompiled ABKit 0.2.11 for musl and its private runtime. Open a browser block in Tern and use the usual split controls to place it alongside a terminal or another block. The archive can be installed and launched offline, but websites still need network access.

The browser runs with the ordinary user's permissions, without root. It has no process sandbox and does not require user namespaces or bubblewrap; visit only trusted content. If ABHost is missing or fails, the browser reports an error rather than falling back to an in-process engine. Existing system HTTP(S) proxy settings are preserved; custom proxies for individual pages are not supported in this bundle. Browser operation on the target CentOS systems has not yet been verified.

When an older X11 server lacks Present and cannot share memory, adaptive and fast send changed page regions in small batches. A slow page can catch up progressively while the terminal beside it remains available. Safe keeps full-page uploads.

### Choose a launch mode

All three launchers are in the same archive. Execute them rather than sourcing them. Each selects `TERN_CENTOS7_MODE` only for that launch, leaves the caller's environment and saved settings alone, and accepts the same Tern arguments. Quote paths with spaces, for example `"/path with spaces/${bundle}/run.csh" --version`.

| Launcher | Mode | When to use it |
| --- | --- | --- |
| `run.csh` | `adaptive` | Start here. On X11 without Present, batches window geometry queries and tightens in-flight byte and frame limits when X11 replies slow down. |
| `run-fast.csh` | `fast` | Try when the default still feels slow. Uses higher fixed limits on in-flight bytes and frames on X11 without Present. |
| `run-safe.csh` | `safe` | Roll back to the conservative upload path and earlier visual defaults if the other modes show glitches or regressions. |

**Save your work and quit Tern normally, completely, before switching modes.** If the GUI is still running, another launch can hand its request to that process, which keeps the previous mode. Once it has exited, run the desired launcher. Do not kill Tern or remove its configuration, daemon socket, or session data to switch modes.

Adaptive and fast default to an opaque window with no overscroll bounce and a 60 fps ceiling. Adaptive normally paces background work around 30 fps; 60 fps is a ceiling, not a target. Safe keeps the earlier transparent material, overscroll bounce and 30 fps default.

On older servers, adaptive and fast prioritize typing and its terminal echo over bulk output. Without Present, they can also reuse pixels across larger scroll jumps when output arrives in batches.

Values saved in the settings file take precedence over the selected mode's defaults. The older 30 fps default is indistinguishable from an unset value if it was never saved, so the selected mode's default applies. To keep adaptive's X11 behavior while capping the frame rate at 30 fps, launch adaptive and select 30 fps in Settings.

Tern's built-in language services (LSP) are unavailable in all three modes. Older settings that enabled them, commands, and plugins cannot turn them on. This does not affect external omp sessions or their own language services.

Files and Explorer do not show live Git status in any launch mode. Explicit Git views, manual Git actions, editor change markers, and automatic fetching are unchanged.

### Diagnose display and keyboard issues

Run `./diagnose.csh` from the extracted directory for CPU and memory usage, X11 geometry and latency, XInput and XKB versions, and the special keys advertised by the server. It tests editing and history bindings in a clean tcsh without loading your startup files. This does not launch Tern, read your keystrokes or history, or upload a report. Missing tools and unavailable displays are reported separately. To save a copy, run `./diagnose.csh > tern-diagnose.txt` and review it before sharing.

The script infers the keyboard mode from server capabilities. To check the mapping actually loaded in Tern, copy diagnostics from the sidebar's input method menu. `server-XKB` and `server-core` use the X server's map; `local-XKB` and `built-in-US` indicate a local fallback.

If adaptive or fast causes trouble, first quit Tern normally and retry with `run-safe.csh`. If troubleshooting calls for a previous archive, extract it alongside this one and use its original `run.csh` after quitting the current GUI; do not overwrite either bundle or delete your settings.

### X11 compatibility

The bundled Mesa driver handles software Vulkan X11 swapchains with core X11 uploads when the server lacks Present, as on the older Exceed server. It skips Present requests that would otherwise close the X11 connection before the first frame. X11 servers with Present keep the regular upload path in all three modes.

On this no-Present path, each swapchain keeps a client copy of the last frame and a server pixmap. A valid damage hint estimates which pixels to scan, and Mesa checks those pixels against the cached frame. Adaptive and fast can verify vertical scrolling against the entire cached frame, move the matching pixels on the server, and upload only newly exposed areas and corrections. They can keep scattered changes in several tight rectangles when that saves transfer work, or fall back to a direct partial or full-frame upload. Safe retains the earlier upload path, which combines highly fragmented changes into one bounding rectangle.

With no reliable damage hint, Mesa can compare the frames itself and use a full-window copy from the pixmap. That restores exposed content on the next present. If the cache or pixmap cannot be created, or the format is unsupported, Mesa uploads the entire frame directly to the window.

Window geometry is validated before the first upload and then checked asynchronously after presented frames, without consuming X events or reordering the uploads and copies. A changed size is reported as out-of-date, so the rebuilt swapchain uploads a full first frame; a failed check, a destroyed window, or a lost connection is reported as surface lost.

This costs roughly `width x height x 4` bytes for the client cache plus a similar server pixmap per swapchain (server overhead varies), released when the swapchain is destroyed. No target-machine performance measurement is claimed for this path.

The separate input fallback in this package uses traditional X11 input when the server lacks XI2.2. Behavior on XI2.2 and newer servers is unchanged. Touch, fine scrolling and other XI features are limited, and Chinese input depends on XIM. The old WSL run below predates the Mesa fix and does not validate these fallbacks on the company Exceed server. Native Linux 3.10 has not been tested.

Without usable XKB, the legacy input fallback follows the server's keyboard and modifier maps, including printable keys, navigation, F1–F12, Shift+Tab and Num Lock. Ctrl+Insert copies and Shift+Insert pastes. In the CentOS bundle, F12 goes to terminal programs and Ctrl+Shift+F12 opens Tern's developer tools. In a browser block F12 still opens the page inspector.

At an integrated shell prompt, Shift+Home and Shift+End select from the cursor to the start or end of the command line, including soft wraps. Full-screen programs such as Vim receive the original key combinations instead.

Interactive tcsh sessions support Home and End, Ctrl+Left and Ctrl+Right to move by word, Ctrl+Backspace and Ctrl+Delete to delete by word, and Delete to remove the next character. Shift+Tab cycles backward through completions. Type a prefix and press Up or Down to search history, or use Ctrl+R to search backward. Your startup files can override these bindings.

Tern tracks the current directory and command status without editing `.tcshrc`, `.cshrc` or `.login`. Because tcsh has no alternate startup-file option, system-wide startup scripts may see a temporary home directory; user startup files run with the real home. `tcsh -f` skips startup files and integration.

Not yet re-checked on the company Exceed server: these keyboard mappings, opening files from slow folders in Files/Explorer without blocking the window, and lighter first-launch defaults (CPU rendering, lower frame rate, reduced motion) that leave saved settings unchanged.

## Prior WSL run (Tern v1.0.4)

The following commands are historical evidence, not prerequisites. `build.sh` now replaces the old compile entry; `package.sh` and `verify.sh` replace the manual packaging and archive checks. The old Release was built from `/root/tern` on Ubuntu 26.04 in WSL:

```sh
bash /root/centos7-compat/tern3/build/compile.sh --release
old=/root/centos7-compat/tern3
elf=$old/target/x86_64-unknown-linux-gnu/release/tern
out=$(mktemp -d "$old/bundle/.release-dispatch.XXXXXXXX")
bash "$old/bundle/package.sh" "$elf" "$out/tern-centos7-x86_64.tar.gz"
readelf -VW "$elf"
```

See `build/cargo-release.log` and `build/elf-release-evidence.txt` under the old tree: Cargo finished the optimized `release` profile, and the main ELF's highest glibc symbol requirement was `GLIBC_2.16`. Luau needed CentOS-compatible C++ headers (devtoolset-11 11.2.1); objects built against Ubuntu headers had to be rebuilt. The bundle carried matching private `libstdc++` and `libgcc_s` via relative RPATH. A linked `memfd_create` syscall shim avoided a newer glibc wrapper but did not prove support on a native 3.10 kernel.

The old archive had no enclosing directory. The one-off Windows `Deploy-TernCentOS7.ps1 -Archive … -Try` helper launched that exact Release on CentOS 7.9 in WSL as the unprivileged `centosrun` account. It used glibc 2.17, TCP X11 and the bundled Mesa 25.0.5 Lavapipe driver. Tern's `ls --json`, `send … text`, `send … keys Enter`, and `capture` confirmed `/bin/tcsh` returned `469` for `365 + 104`. That verified the pane, not physical keyboard forwarding. Neither the old tree nor the Windows helper is used by the new recipe.
