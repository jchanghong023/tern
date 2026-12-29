//! The X11 input method row follows the column between rail and vertical tabs.
//! The status opens diagnostics; the separate restart never relaunches the app.

use std::borrow::Cow;

use stencil_i18n::tr;
use stencil_kit::{Menu, MenuItem};
use stencil_platform::{Host, XimState, XimStatus};
use stencil_ui::{NodeId, ui};
use tern_icons::Icon;

use super::{Tern, commands::Command, menus, shell, tabbar, vtabs};

#[derive(Debug, Default)]
pub(super) struct Indicator {
	pub(super) status:  Option<XimStatus>,
	pub(super) request: Option<Command>,
	row:                Option<Row>,
}

#[derive(Debug)]
struct Row {
	root:     NodeId,
	value:    NodeId,
	restart:  NodeId,
	vertical: bool,
	locale:   stencil_i18n::Locale,
}

fn connection(state: XimState) -> Cow<'static, str> {
	match state {
		XimState::NotConfigured => tr!("core.ime.not_configured"),
		XimState::Disabled => tr!("core.ime.disabled"),
		XimState::Idle => tr!("core.ime.idle"),
		XimState::Connecting => tr!("prefs.host.connecting"),
		XimState::Unavailable => tr!("core.ime.unavailable"),
		XimState::TimedOut => tr!("core.ime.timed_out"),
		XimState::Retrying => tr!("core.ime.retrying"),
		XimState::Connected => tr!("prefs.host.connected"),
	}
}

/// Preedit is empty between every two words. Only an engine identifier, never
/// the absence of preedit, tells us the user switched to the US keyboard.
fn label(status: &XimStatus) -> Cow<'_, str> {
	if status.state != XimState::Connected
		&& !(status.state == XimState::Idle && status.engine.is_some())
	{
		return connection(status.state);
	}
	match status.engine.as_deref() {
		Some("libpinyin") => tr!("core.ime.intelligent_pinyin"),
		Some("pinyin") => tr!("core.ime.pinyin"),
		Some("xkb:us::eng") => tr!("core.ime.english_us"),
		Some(name) => Cow::Borrowed(name),
		None => connection(status.state),
	}
}

fn menu(app: &mut Tern) {
	let indicator = &app.sidebar.ime;
	let (Some(row), Some(status)) = (&indicator.row, &indicator.status) else {
		return;
	};
	let heading = format!("IBus · {}", connection(status.state));
	let menu = Menu::default().items(vec![
		MenuItem::section(heading),
		menus::item(Command::CopyInputMethodDiagnostics),
		MenuItem::separator(),
		menus::item(Command::RestartTern),
	]);
	menus::toggle_above(app, row.root, menu);
}

fn mount(app: &mut Tern, vertical: bool) -> Row {
	let parent = if vertical {
		app.regions.sidebar
	} else {
		tabbar::strip(app)
	};
	let before = if vertical { "tn-vt-find" } else { "tb-set" };
	let ui = &mut app.ui;
	let anchor = ui
		.children(parent)
		.iter()
		.copied()
		.find(|&n| ui.has_class(n, before));
	let mut value = None;
	let mut restart = None;
	let root = ui!(retain ui, parent =>
		<div class="tn-ime" on:pointerdown={|_, ev| ev.keep_focus()}>
			<button class="tn-ime-status" aria-haspopup="menu" on:click={|doc, _| super::defer(doc, menu)}>
				<i:keyboard/><span class="tn-ime-label">{tr!("core.ime.label")}</span>
				<span ref={&mut value} class="tn-ime-value"/>
			</button>
			<button ref={&mut restart} class="icon-btn tn-ime-restart" title={Command::RestartInputMethod.title()}
				aria-label={Command::RestartInputMethod.label()}
				on:click={|doc, _| super::defer(doc, |app| Command::RestartInputMethod.run(app))}><i:refresh/></button>
		</div>
	);
	ui.insert_before(parent, root, anchor);
	Row {
		root,
		value: value.expect("input method value"),
		restart: restart.expect("restart input method"),
		vertical,
		locale: stencil_i18n::active_locale(),
	}
}

pub(super) fn sync(app: &mut Tern, host: &mut Host) {
	match app.sidebar.ime.request.take() {
		Some(Command::RestartInputMethod) => {
			host.reconnect_xim();
			stencil_kit::toast(&mut app.ui, &tr!("core.ime.restarting"), "");
		},
		Some(Command::CopyInputMethodDiagnostics) => {
			if let Some(report) = host.xim_diagnostics() {
				let settings = &app.session.settings;
				app.ui.copy(format!(
					"Tern {} terminal_ime={} editor_ime={}\n{report}",
					crate::VERSION,
					settings.terminal_ime,
					settings.editor_ime
				));
				stencil_kit::toast(&mut app.ui, &tr!("core.ime.copied"), "");
			}
		},
		_ => {},
	}
	let vertical = vtabs::vertical(app);
	let column = shell::layout(app).is_some() && vtabs::column(app);
	let status = host.xim_status(column);
	let visible = column && status.is_some();
	let indicator = &mut app.sidebar.ime;
	if indicator
		.row
		.as_ref()
		.is_some_and(|row| !visible || row.vertical != vertical || row.locale != app.last_locale)
		&& let Some(row) = indicator.row.take()
	{
		app.ui.remove(row.root);
	}
	if visible && let Some(current) = &status {
		if indicator.row.is_some() && indicator.status == status {
			return;
		}
		if indicator.row.is_none() {
			app.sidebar.ime.row = Some(mount(app, vertical));
		}
		let row = app.sidebar.ime.row.as_ref().expect("mounted input method");
		app.ui.set_text(row.value, &label(current));
		app.ui
			.set_attr(row.restart, "disabled", !restartable(current));
	}
	app.sidebar.ime.status = status;
}

pub(super) fn restartable(status: &XimStatus) -> bool {
	status.state != XimState::Disabled
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn an_unreported_engine_is_not_english_and_disconnect_supersedes_the_old_name() {
		let mut status = XimStatus { state: XimState::Connected, engine: None };
		let unknown = label(&status).into_owned();
		status.engine = Some("xkb:us::eng".into());
		let english = label(&status).into_owned();
		assert_ne!(unknown, english);
		status.engine = Some("libpinyin".into());
		let pinyin = label(&status).into_owned();
		assert_ne!(pinyin, english);
		status.state = XimState::Unavailable;
		assert_ne!(label(&status), pinyin);
		assert!(restartable(&status));
		status.state = XimState::Disabled;
		assert!(!restartable(&status));
	}
}
