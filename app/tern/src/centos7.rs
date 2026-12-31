//! The offline launcher selects a fully prepared runtime before invoking Tern.
//! Shells follow the public file; running processes keep their own libraries.

use std::{
	env, fs,
	io::{self, Read as _, Write as _},
	os::unix::{ffi::OsStrExt as _, fs::OpenOptionsExt as _},
	path::PathBuf,
};

/// Private command directory containing only the link to the installed launcher.
/// Never put the user's download folder on PATH.
pub fn bin() -> Option<PathBuf> {
	if !crate::settings::CENTOS7_CORE {
		return None;
	}
	env::var_os("TERN_CENTOS7_BIN").map(PathBuf::from)
}

/// The launcher's private host/profile directory, shared by the client,
/// windows and daemon even if the cache or writable tmpfs changes.
fn restart_file() -> Option<PathBuf> {
	bin()?;
	let runtime = PathBuf::from(env::var_os("TERN_CENTOS7_RUNTIME")?);
	let dir = match env::var_os("TERN_CENTOS7_ROOT") {
		Some(root) => PathBuf::from(root).join("hosts").join(runtime.file_name()?),
		None => runtime,
	};
	Some(dir.join("restart.target"))
}

/// Pin the requesting CLI's immutable executable until the daemon has
/// handed over. Ordinary commands never publish anything. The lock both
/// serializes restarts and makes a record left by a killed client inert.
pub(crate) fn pin_restart() -> io::Result<Option<fs::File>> {
	let Some(path) = restart_file() else {
		return Ok(None);
	};
	let exe = env::current_exe()?;
	let mut file = stencil_os::fs::private_files()
		.write(true)
		.create(true)
		.custom_flags(libc::O_NOFOLLOW)
		.open(path)?;
	file.try_lock().map_err(io::Error::from)?;
	file.set_len(0)?;
	file.write_all(exe.as_os_str().as_bytes())?;
	Ok(Some(file))
}

/// Only read in response to a restart, never on the periodic update check.
/// Both the daemon and the window exec the same path directly, keeping
/// inherited sockets, process environment and PTYs out of the launcher.
pub(crate) fn restart_target() -> Option<PathBuf> {
	let path = restart_file()?;
	let mut file = fs::File::options()
		.read(true)
		.custom_flags(libc::O_NOFOLLOW)
		.open(path)
		.ok()?;
	if !matches!(file.try_lock_shared(), Err(fs::TryLockError::WouldBlock)) {
		return None;
	}
	let mut bytes = Vec::new();
	file.read_to_end(&mut bytes).ok()?;
	let exe = PathBuf::from(std::ffi::OsStr::from_bytes(&bytes));
	(exe.is_absolute() && exe.ends_with("bin/tern")).then_some(exe)
}

/// Pin resources to the executable actually loaded, not the previous process's
/// environment or a link that could change during this process's lifetime.
///
/// # Safety
/// Must run before any other thread starts.
pub unsafe fn prepare_runtime() {
	if !crate::settings::CENTOS7_CORE {
		return;
	}
	let Some(dirs) = env::var_os("TERN_CENTOS7_DATA_DIRS") else {
		return;
	};
	if let Some(bin) = bin()
		&& let Ok(path) = fs::read_link(bin.join("tern"))
	{
		stencil_platform::set_launcher_path(path);
	}
	let exe = env::current_exe().expect("cannot locate the running Tern executable");
	let root = exe
		.parent()
		.and_then(std::path::Path::parent)
		.expect("missing Tern runtime");
	let mut data = root.join("share").into_os_string();
	data.push(":");
	data.push(dirs);
	let driver = root.join("icd/lvp_icd.json");
	let layers = root.join("layers");
	// SAFETY: the caller runs no other thread.
	unsafe {
		env::set_var("VK_DRIVER_FILES", &driver);
		env::set_var("VK_ICD_FILENAMES", driver);
		env::set_var("VK_LAYER_PATH", &layers);
		env::set_var("VK_IMPLICIT_LAYER_PATH", layers);
		env::set_var("XKB_CONFIG_ROOT", root.join("share/X11/xkb"));
		env::set_var("XLOCALEDIR", root.join("share/X11/locale"));
		env::set_var("XDG_DATA_DIRS", data);
		env::set_var("STENCIL_WEBKIT_DIR", root.join("browser"));
	}
}
