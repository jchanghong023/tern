//! Each child installs its own global subscriber and panic hook.

#![cfg(native)]

use std::{fs, process::Command};

use stencil_trace::{Config, CrashHooks, crash, flush, init};

#[test]
fn independent_logs() {
	if std::env::var_os("STENCIL_TRACE_SPLIT_CHILD").is_some() {
		init(
			Config::new("App", "app")
				.with_env_prefix("STENCIL_TRACE_SPLIT")
				.without_stderr()
				.with_crash_reports(CrashHooks::default()),
		);
		tracing::info!(target: "stencil", "ordinary probe");
		tracing::warn!(target: "stencil", "warning probe");
		tracing::error!(target: "stencil", "error probe");
		flush();
		assert!(std::panic::catch_unwind(|| panic!("panic probe")).is_err());
		return;
	}

	for blocked in ["normal", "errors", "error-file"] {
		let root = tempfile::tempdir().expect("scratch");
		let normal = root.path().join("normal");
		let errors = root.path().join("errors");
		if blocked == "error-file" {
			fs::create_dir_all(errors.join("app.log")).expect("block just the error file");
		} else {
			fs::write(root.path().join(blocked), "not a directory").expect("block directory");
		}
		let status = Command::new(std::env::current_exe().expect("test binary"))
			.args(["--exact", "independent_logs"])
			.env("STENCIL_TRACE_SPLIT_CHILD", "1")
			.env("STENCIL_TRACE_SPLIT_LOG_DIR", &normal)
			.env("STENCIL_TRACE_SPLIT_ERROR_LOG_DIR", &errors)
			.env_remove("STENCIL_TRACE_SPLIT_LOG")
			.env_remove("STENCIL_TRACE_SPLIT_TRACE")
			.status()
			.expect("child");
		assert!(status.success(), "blocked {blocked}");
		let errors_only = blocked == "normal";
		let output = if errors_only { &errors } else { &normal };
		let text = fs::read_to_string(output.join("app.log")).expect("surviving log");
		assert_eq!(text.contains("ordinary probe"), !errors_only);
		assert_eq!(text.contains("warning probe"), !errors_only);
		assert!(text.contains("error probe"));
		assert!(text.contains("panic probe"));
		let reports = if blocked == "errors" {
			&normal
		} else {
			&errors
		};
		let pending = crash::pending(&reports.join(crash::DIR));
		assert_eq!(pending.len(), 1);
		assert!(
			fs::read_to_string(&pending[0])
				.expect("report")
				.contains("panic probe")
		);
	}
}
