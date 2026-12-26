//! Rejects language server queries without dispatching work to a file host.

use std::{path::Path, rc::Rc};

use mlua::{Lua, UserData, UserDataMethods, Value};
use tern_plugins::replica::cap::authorize;

use super::{Caller, Shared, borrow, cap::Grants};
use crate::session::hosts::LOCAL;

pub(super) struct LspCx<'a> {
	pub(super) app:    Shared<'a>,
	pub(super) caller: Rc<Caller>,
}

fn coordinate(value: Value) -> mlua::Result<usize> {
	match value {
		Value::Integer(n) if n >= 1 => Ok(n as usize),
		Value::Number(n) if n >= 1.0 && n.fract() == 0.0 => Ok(n as usize),
		_ => Err(mlua::Error::runtime(stencil_i18n::tr!("cli.plugins_cx_lsp.position").into_owned())),
	}
}

impl LspCx<'_> {
	fn query(&self, lua: &Lua, path: String, line: Value, col: Value) -> mlua::Result<()> {
		let app = borrow(&self.app)?;
		if let Caller::Plugin(plugin) = self.caller.as_ref() {
			let approved = app.session.plugin_approvals(LOCAL, plugin, "window");
			let granted = lua.app_data_ref::<Grants>().is_some_and(|declared| {
				authorize(&declared.0, approved)
					.iter()
					.any(|name| name == "lsp")
			});
			if !granted {
				return Err(mlua::Error::runtime(
					stencil_i18n::tr!("cli.plugins_cx_lsp.not_granted").into_owned(),
				));
			}
		}
		if !Path::new(&path).is_absolute() {
			return Err(mlua::Error::runtime(
				stencil_i18n::tr!("cli.plugins_cx_lsp.absolute_path").into_owned(),
			));
		}
		coordinate(line)?;
		coordinate(col)?;
		Err(mlua::Error::runtime(stencil_i18n::tr!("files_carly.editor.lsp_disabled").into_owned()))
	}
}

impl UserData for LspCx<'_> {
	fn add_methods<M: UserDataMethods<Self>>(methods: &mut M) {
		for method in ["definition", "hover"] {
			methods.add_method(method, |lua, cx, (path, line, col): (String, Value, Value)| {
				cx.query(lua, path, line, col)
			});
		}
		methods.add_method(
			"references",
			|lua, cx, (path, line, col, _): (String, Value, Value, Option<bool>)| {
				cx.query(lua, path, line, col)
			},
		);
	}
}

#[cfg(all(test, unix))]
mod tests {
	use std::time::Duration;

	use super::*;
	use crate::{
		plugins::cx::{
			scoped,
			tests::{Dir, window_vm},
		},
		session::Session,
		settings::Settings,
		view::Tern,
	};

	#[test]
	fn plugin_queries_reject_even_approved_valid_requests_without_waiting() {
		let dir = Dir(std::env::temp_dir().join(format!("tern-cx-lsp-{}", std::process::id())));
		let vm = window_vm(&dir);
		let mut app = Tern::new(Session::new(Settings::default(), dir.0.clone(), true));
		let caller = Caller::Plugin("test".into());
		let error = |app: &mut Tern, code: &str| {
			vm.call("lsp", Duration::from_secs(10), |lua| {
				scoped(lua, app, &caller, |cx| {
					lua.globals().set("cx", cx)?;
					lua.load(code).exec()
				})
			})
			.unwrap_err()
			.message
		};
		let hover = "cx.lsp:hover('/tmp/test.rs', 1, 1)";
		assert!(error(&mut app, hover).contains("not granted"));
		vm.lua().set_app_data(Grants(vec!["lsp".into()]));
		assert!(error(&mut app, hover).contains("not granted"));
		app.session
			.settings
			.plugin_grants
			.insert("test/window".into(), vec!["lsp".into()]);
		assert!(error(&mut app, "cx.lsp:definition('file.rs', 1, 1)").contains("absolute path"));
		assert!(
			error(&mut app, "cx.lsp:references('/tmp/test.rs', 0, 1)")
				.contains("integers starting at 1")
		);
		assert!(
			error(&mut app, "cx.lsp:hover('/tmp/test.rs', 1, 1.5)").contains("integers starting at 1")
		);
		let disabled = stencil_i18n::tr!("files_carly.editor.lsp_disabled");
		for query in [
			hover,
			"cx.lsp:definition('/tmp/test.rs', 1, 1)",
			"cx.lsp:references('/tmp/test.rs', 1, 1, false)",
		] {
			assert!(error(&mut app, query).contains(disabled.as_ref()));
		}
	}
}
