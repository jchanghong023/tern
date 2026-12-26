# Tern for CentOS 7 x86_64

## Build on Ubuntu

Use an existing Ubuntu 26.04 x86_64 development environment (WSL is fine) with the standard Tern tools, including `just` and `rustup` with Cargo on `PATH`. No Docker is needed. From the repository root:

```sh
just -f tools/centos7/justfile package-centos7
```

From `tools/centos7`, use `just package-centos7`. Both run from the repository root and take the version from the latest released heading in `app/tern/CHANGELOG.md`, without a `v` prefix. The recipe runs `setup.sh`, `driver.sh`, `mesa-deps.sh`, `mesa.sh`, `loader.sh`, `build.sh`, then `package.sh`, which runs `verify.sh` before publishing.

The first run needs network access for missing Ubuntu packages, build inputs and Cargo dependencies. If Ubuntu packages are missing, setup installs them when run as root; as a regular user it prints the apt command to run before retrying. `mesa.sh` builds the patched Lavapipe driver from pinned Mesa 25.0.5 source. It uses Ninja from setup and automatically caches missing host build tools such as Meson and Python Mako without installing them system-wide. Reruns reuse the compatibility cache (`$HOME/centos7-compat/tern-cache` by default; set `CENTOS7_CACHE` to override) and Cargo's build cache. Runs sharing a checkout or compatibility cache take turns.

The recipe writes `dist/tern-<version>-centos7-x86_64.tar.gz` and its `.tar.gz.sha256` sidecar. The archive has a single top-level directory named `tern-<version>-centos7-x86_64`.

## Run offline from csh or tcsh

Copy both files to the same directory on CentOS 7 x86_64. Use an ordinary account with a working X11 `DISPLAY`. Substitute the version from your archive:

```csh
set bundle = tern-1.0.4-centos7-x86_64
sha256sum -c "${bundle}.tar.gz.sha256" && \
    tar -xzf "${bundle}.tar.gz" && \
    ./${bundle}/run.csh
```

The bundle loads private libraries and uses Mesa Lavapipe for CPU rendering. It uses the host's glibc and X11 display; it does not install system libraries. This is an unofficial build and does not auto-update.

The bundled Mesa driver handles software Vulkan X11 swapchains with core X11 uploads when the server lacks Present, as on the older Exceed server. It skips Present requests that would otherwise close the X11 connection before the first frame. Servers with Present and other paths are unchanged.

For this no-Present path, each swapchain keeps one packed client copy of the last presented frame and one server pixmap. When this CentOS 7-gated XCB Vulkan path supplies a valid damage hint, it is only a conservative estimate (layer 0, physical pixels clipped to the swapchain bounds) that bounds Mesa's scan: on an established cache, Mesa narrows it further against the cached frame and uploads only the changed pixels within it to the pixmap with `PutImage` and copies them to the window with `CopyArea`; when the changes are highly fragmented Mesa collapses them to the tight bounding box of the changed pixels within the hint, using fewer requests at the cost of also transferring unchanged pixels inside that box. With no reliable hint — a new chain, a resize, Expose/remap or forced refresh, or failed, stale, uncertain, or malformed damage — it falls back to its own diff against the cached frame plus a full-window `CopyArea` (a full-frame upload on the first frame or broad changes); the pixmap copy thereby restores exposed or occluded content on that present, with no repaint until the application presents again. If the client cache cannot be allocated, the server pixmap cannot be created, or the format is unsupported, it falls back to the previous full-frame direct `PutImage` to the window.

Window geometry is validated before the first upload and then checked asynchronously after presented frames, without consuming X events or reordering the uploads and copies. A changed size is reported as out-of-date, so the rebuilt swapchain uploads a full first frame; a failed check, a destroyed window, or a lost connection is reported as surface lost.

This costs roughly `width x height x 4` bytes for the client cache plus a similar server pixmap per swapchain (server overhead varies), released when the swapchain is destroyed. No performance measurement is claimed for this path.

The separate input fallback in this package uses traditional X11 input when the server lacks XI2.2. Behavior on XI2.2 and newer servers is unchanged. Touch, fine scrolling and other XI features are limited, and Chinese input depends on XIM. The old WSL run below predates the Mesa fix and does not validate these fallbacks on the company Exceed server. Native Linux 3.10 has not been tested.

Not yet re-checked on the company Exceed server: arrow keys are now read from the server's core keyboard map when XKB is absent, Files/Explorer file opening no longer blocks the window while a slow path resolves (late results are dropped), and a first launch uses lighter defaults (CPU rendering, lower frame rate, reduced motion) without changing saved settings.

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
