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

The bundled X11 compose and locale tables come from the pinned CentOS 7 `libX11-common-1.6.7-5.el7_9.noarch.rpm` to match the bundled `libxkbcommon`. Tables that include the shared Compose rules use `%S` to resolve them inside the bundle, not under the host's `/usr/share/X11/locale`; language-specific rules are preserved. The bundle also aliases `C.utf8` to `en_US.UTF-8` so Compose and dead keys work with `LANG=C.utf8`. The RPM attribution and license notices are recorded under `provenance/centos7/` and `licenses/centos7/`; the remaining host noarch data is the DejaVu fallback font listed in `provenance/noarch-data.tsv`.

### Browser blocks

The bundle includes precompiled ABKit 0.2.11 for musl and its private runtime. Open a browser block in Tern and use the usual split controls to place it alongside a terminal or another block. The archive can be installed and launched offline, but websites still need network access.

The browser runs with the ordinary user's permissions, without root. It has no process sandbox and does not require user namespaces or bubblewrap; visit only trusted content. If ABHost is missing or fails, the browser reports an error rather than falling back to an in-process engine. Existing system HTTP(S) proxy settings are preserved; custom proxies for individual pages are not supported in this bundle. Browser operation on the target CentOS systems has not yet been verified.

### Choose a launch mode

All three launchers are in the same archive. Execute them rather than sourcing them. Each selects `TERN_CENTOS7_MODE` only for that launch, leaves the caller's environment and saved settings alone, and accepts the same Tern arguments. Quote paths with spaces, for example `"/path with spaces/${bundle}/run.csh" --version`.

| Launcher | Mode | When to use it |
| --- | --- | --- |
| `run.csh` | `adaptive` | Start here. On X11 without Present, batches window geometry queries and tightens in-flight byte and frame limits when X11 replies slow down. |
| `run-fast.csh` | `fast` | Try when the default still feels slow. Uses higher fixed limits on in-flight bytes and frames on X11 without Present. |
| `run-safe.csh` | `safe` | Roll back to the conservative upload path and earlier visual defaults if the other modes show glitches or regressions. |

**Save your work and quit Tern normally, completely, before switching modes.** If the GUI is still running, another launch can hand its request to that process, which keeps the previous mode. Once it has exited, run the desired launcher. Do not kill Tern or remove its configuration, daemon socket, or session data to switch modes.

Adaptive and fast default to an opaque window with no overscroll bounce and a 60 fps ceiling. Adaptive normally paces background work around 30 fps; 60 fps is a ceiling, not a target. Safe keeps the earlier transparent material, overscroll bounce and 30 fps default.

Values saved in the settings file take precedence over the selected mode's defaults. The older 30 fps default is indistinguishable from an unset value if it was never saved, so the selected mode's default applies. To keep adaptive's X11 behavior while capping the frame rate at 30 fps, launch adaptive and select 30 fps in Settings.

Tern's built-in language services (LSP) are unavailable in all three modes. Older settings that enabled them, commands, and plugins cannot turn them on. This does not affect external omp sessions or their own language services.

Files and Explorer do not show live Git status in any launch mode. Explicit Git views, manual Git actions, editor change markers, and automatic fetching are unchanged.

### Diagnose a slow or blank display

Run `./diagnose.csh` from the extracted directory to see CPU availability and sampled load, memory and swap, and available X11 details such as screen geometry, extensions, maximum request size, and request round-trip time. It does not launch Tern, collect terminal contents or upload a report. Optional probes are marked unavailable when their host tools or the configured display cannot be used. To save a local copy, run `./diagnose.csh > tern-diagnose.txt` and review it before sharing.

If adaptive or fast causes trouble, first quit Tern normally and retry with `run-safe.csh`. If troubleshooting calls for a previous archive, extract it alongside this one and use its original `run.csh` after quitting the current GUI; do not overwrite either bundle or delete your settings.

### X11 compatibility

The bundled Mesa driver handles software Vulkan X11 swapchains with core X11 uploads when the server lacks Present, as on the older Exceed server. It skips Present requests that would otherwise close the X11 connection before the first frame. X11 servers with Present keep the regular upload path in all three modes.

On this no-Present path, each swapchain keeps a client copy of the last frame and a server pixmap. A valid damage hint estimates which pixels to scan, and Mesa checks those pixels against the cached frame. Adaptive and fast can verify vertical scrolling against the entire cached frame, move the matching pixels on the server, and upload only newly exposed areas and corrections. They can keep scattered changes in several tight rectangles when that saves transfer work, or fall back to a direct partial or full-frame upload. Safe retains the earlier upload path, which combines highly fragmented changes into one bounding rectangle.

With no reliable damage hint, Mesa can compare the frames itself and use a full-window copy from the pixmap. That restores exposed content on the next present. If the cache or pixmap cannot be created, or the format is unsupported, Mesa uploads the entire frame directly to the window.

Window geometry is validated before the first upload and then checked asynchronously after presented frames, without consuming X events or reordering the uploads and copies. A changed size is reported as out-of-date, so the rebuilt swapchain uploads a full first frame; a failed check, a destroyed window, or a lost connection is reported as surface lost.

This costs roughly `width x height x 4` bytes for the client cache plus a similar server pixmap per swapchain (server overhead varies), released when the swapchain is destroyed. No target-machine performance measurement is claimed for this path.

The separate input fallback in this package uses traditional X11 input when the server lacks XI2.2. Behavior on XI2.2 and newer servers is unchanged. Touch, fine scrolling and other XI features are limited, and Chinese input depends on XIM. The old WSL run below predates the Mesa fix and does not validate these fallbacks on the company Exceed server. Native Linux 3.10 has not been tested.

Not yet re-checked on the company Exceed server: arrow keys are now read from the server's core keyboard map when XKB is absent, Files/Explorer file opening no longer blocks the window while a slow path resolves (late results are dropped), and a first launch uses lighter defaults (CPU rendering, lower frame rate, reduced motion) without changing saved settings.

The bundled compose table now comes from CentOS 7 `libX11-common` instead of the Ubuntu host's `libx11-data`, with `C.utf8` aliased to `en_US.UTF-8` in `locale.alias`, so the dead_hamza compose rules unsupported by the bundled `libxkbcommon` are no longer loaded at startup. This changes only compose-key data; XKB keymap reading and its layout fallback are unchanged.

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
