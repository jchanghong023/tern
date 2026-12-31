//! Identify Files paths off the UI thread before routing and opening them.

use std::{
	collections::VecDeque,
	path::{Path, PathBuf},
};

#[cfg(native)]
use super::{Capability, hosts};
use super::{RootKey, Tern, file};
use crate::plugins::Origin;

pub(super) enum Source {
	Tree {
		focus_editor: bool,
		grow:         Option<stencil_ui::gfx::Rect>,
	},
	Explorer,
	Direct,
	Drop {
		next_split: Option<crate::layout::Dir>,
		limit:      usize,
		finish:     Box<dyn FnOnce(&mut Tern, bool)>,
	},
}

#[derive(Default)]
pub(super) struct Queue {
	preview:    Option<Pending>,
	explicit:   Vec<Pending>,
	ticket:     u64,
	foreground: u64,
}

struct Batch {
	source:     Source,
	context:    Context,
	preview:    bool,
	background: bool,
	ticket:     u64,
	opens:      VecDeque<file::Open>,
	last:       Option<u64>,
	taken:      bool,
}

struct Context {
	tab:    Option<u64>,
	space:  u64,
	focus:  Option<PaneAt>,
	target: Option<PaneAt>,
	root:   Option<RootKey>,
	keys:   Option<stencil_ui::NodeId>,
}

struct PaneAt {
	id:    u64,
	epoch: Option<u64>,
	dir:   PathBuf,
}

impl PaneAt {
	fn capture(pane: &crate::session::Pane) -> Self {
		Self { id: pane.id, epoch: pane.file().map(|f| f.epoch), dir: pane.dir.path.clone() }
	}

	fn matches(&self, pane: &crate::session::Pane) -> bool {
		self.id == pane.id && self.epoch == pane.file().map(|f| f.epoch) && self.dir == pane.dir.path
	}
}

impl Context {
	fn capture(app: &Tern, source: &Source, target: Option<u64>) -> Self {
		Self {
			tab:    app.session.tab().map(|tab| tab.id),
			space:  app.session.current_space().id,
			keys:   app.ui.focused(),
			focus:  app.session.focused().map(PaneAt::capture),
			target: target
				.and_then(|id| app.session.pane(id))
				.map(PaneAt::capture),
			root:   matches!(source, Source::Tree { .. } | Source::Direct)
				.then(|| app.session.files.root().map(|root| root.key.clone()))
				.flatten(),
		}
	}

	fn current(&self, app: &Tern) -> bool {
		self.tab == app.session.tab().map(|tab| tab.id)
			&& self.space == app.session.current_space().id
			&& match (&self.focus, app.session.focused()) {
				(None, None) => true,
				(Some(at), Some(pane)) => at.matches(pane),
				_ => false,
			}
			&& self
				.target
				.as_ref()
				.is_none_or(|at| app.session.pane(at.id).is_some_and(|pane| at.matches(pane)))
	}
}

impl Batch {
	fn current(&self, app: &Tern) -> bool {
		self.context.current(app)
			&& (!self.preview || {
				(super::phone::is_open(app)
					|| (super::shows(app) && super::tab(app) == super::FilesTab::Files))
					&& app.session.files.root().map(|root| &root.key) == self.context.root.as_ref()
					&& (!matches!(self.source, Source::Tree { .. })
						|| app.ui.focused() == self.context.keys
						|| app.ui.focused().is_none())
			})
	}
}

struct Pending {
	batch: Batch,
	work:  Work,
	path:  flume::Receiver<Option<PathBuf>>,
}

struct Work {
	open:      file::Open,
	/// A redirected path needs identification, but must not run the plugin
	/// again.
	pages:     Option<bool>,
	requested: file::Where,
}

pub(super) fn start(app: &mut Tern, source: Source, opens: VecDeque<file::Open>) {
	let Some(first) = opens.front() else { return };
	let preview = matches!(first.how, file::Where::Preview | file::Where::Glimpse);
	cancel_preview(app);
	app.tree.opens.ticket += 1;
	// Reserve focus on intent, not completion. A preview only claims it
	// once opened, since it can still be cancelled.
	if !preview {
		app.tree.opens.foreground = app.tree.opens.ticket;
	}
	let target = match first.how {
		file::Where::Split(pane, _) | file::Where::Replace(pane) => Some(pane),
		_ => None,
	};
	let context = Context::capture(app, &source, target);
	let batch = Batch {
		source,
		context,
		preview,
		background: false,
		ticket: app.tree.opens.ticket,
		opens,
		last: None,
		taken: false,
	};
	advance(app, batch, None);
}

/// A header-selected viewer replaces the file body in place. Only retire
/// the exact epoch it bound; a retargeted pane must still fail `current`.
pub(in crate::view) fn viewer_bound(app: &mut Tern, id: u64, epoch: u64) {
	let queue = &mut app.tree.opens;
	for pending in queue.preview.iter_mut().chain(&mut queue.explicit) {
		let context = &mut pending.batch.context;
		for at in context.focus.iter_mut().chain(&mut context.target) {
			if at.id == id && at.epoch == Some(epoch) {
				at.epoch = None;
			}
		}
	}
}

impl Pending {
	fn moved(&mut self, from: &file::FileRef, to: &file::FileRef) -> bool {
		let follow = |open: &mut file::Open| {
			let file = &mut open.file;
			if file.host != from.host {
				return false;
			}
			let Ok(rest) = file.path.strip_prefix(&from.path) else {
				return false;
			};
			file.path = if rest.as_os_str().is_empty() {
				to.path.clone()
			} else {
				to.path.join(rest)
			};
			file.host = to.host;
			true
		};
		for open in &mut self.batch.opens {
			follow(open);
		}
		follow(&mut self.work.open)
	}
}

/// Drop even a ready reply for the previous name. Keep the batch's
/// placement, plugin routing stage and drop limit across reidentification.
pub(super) fn moved(app: &mut Tern, from: &file::FileRef, to: &file::FileRef) {
	fn restart(app: &mut Tern, Pending { batch, work, .. }: Pending) {
		if let Some((batch, resolved)) = identify(app, batch, work) {
			advance(app, batch, resolved);
		}
	}
	if let Some(mut pending) = app.tree.opens.preview.take() {
		if pending.moved(from, to) {
			restart(app, pending);
		} else {
			app.tree.opens.preview = Some(pending);
		}
	}
	for i in (0..app.tree.opens.explicit.len()).rev() {
		if app.tree.opens.explicit[i].moved(from, to) {
			let pending = app.tree.opens.explicit.swap_remove(i);
			restart(app, pending);
		}
	}
}

pub(super) fn cancel_stale(app: &mut Tern) {
	crate::filetree::cancel_stale_op_preview(&mut app.session);
	if app
		.tree
		.opens
		.preview
		.as_ref()
		.is_some_and(|pending| !pending.batch.current(app))
	{
		app.tree.opens.preview = None;
	}
	for i in 0..app.tree.opens.explicit.len() {
		if !app.tree.opens.explicit[i].batch.background
			&& !app.tree.opens.explicit[i].batch.current(app)
		{
			app.tree.opens.explicit[i].batch.background = true;
		}
	}
}

pub(super) fn cancel_preview(app: &mut Tern) {
	app.tree.opens.preview = None;
	crate::filetree::cancel_op_preview(&mut app.session);
}

pub(super) fn glimpsing(app: &Tern) -> bool {
	app.tree
		.opens
		.preview
		.as_ref()
		.is_some_and(|pending| pending.work.requested == file::Where::Glimpse)
}

pub(super) fn glimpsing_file(app: &Tern, file: &file::FileRef) -> bool {
	app.tree.opens.preview.as_ref().is_some_and(|pending| {
		pending.work.requested == file::Where::Glimpse && pending.work.open.file == *file
	})
}

pub(super) fn poll(app: &mut Tern) {
	cancel_stale(app);
	if let Some(pending) = app.tree.opens.preview.take() {
		if pending.path.is_empty() && !pending.path.is_disconnected() {
			app.tree.opens.preview = Some(pending);
		} else {
			receive(app, pending);
		}
	}
	for i in (0..app.tree.opens.explicit.len()).rev() {
		let path = &app.tree.opens.explicit[i].path;
		if !path.is_empty() || path.is_disconnected() {
			let pending = app.tree.opens.explicit.swap_remove(i);
			receive(app, pending);
		}
	}
}

fn receive(app: &mut Tern, mut pending: Pending) {
	let resolved = match pending.path.try_recv() {
		Ok(Some(path)) => {
			pending.work.open.file.path = path;
			Some(pending.work)
		},
		Ok(None) => None,
		Err(_) => {
			failed(app, &pending.work.open.file.path);
			pending.batch.taken = true;
			None
		},
	};
	advance(app, pending.batch, resolved);
}

fn advance(app: &mut Tern, mut batch: Batch, mut resolved: Option<Work>) {
	if batch.preview && !batch.current(app) {
		return;
	}
	batch.background |=
		!batch.preview && (!batch.current(app) || batch.ticket < app.tree.opens.foreground);
	loop {
		let mut work = if let Some(work) = resolved.take() {
			work
		} else if let Some(mut open) = batch.opens.pop_front() {
			if let Source::Drop { next_split: Some(dir), .. } = &batch.source
				&& let Some(last) = batch.last
			{
				open.how = file::Where::Split(last, *dir);
			}
			let requested = open.how;
			let work = Work { open, pages: None, requested };
			let Some((kept, identified)) = identify(app, batch, work) else {
				return;
			};
			batch = kept;
			let Some(work) = identified else { continue };
			work
		} else {
			if let Source::Drop { finish, .. } = batch.source
				&& !batch.background
			{
				finish(app, batch.taken);
			}
			return;
		};
		if work.pages.is_none() {
			if let Source::Drop { limit, .. } = &mut batch.source {
				*limit -= 1;
				if *limit == 0 {
					batch.opens.clear();
				}
			}
			let origin = match batch.source {
				Source::Direct => None,
				Source::Drop { .. } => Some(Origin::Drop),
				_ => Some(Origin::Files),
			};
			if let Some(origin) = origin {
				let requested = work.requested;
				let mut refused = false;
				match file::route_open(app, work.open, origin, |app, file| {
					if batch.background || !batch.current(app) {
						refused = true;
						failed(app, &file.path);
						return false;
					}
					prepare_glimpse(app, &mut batch.source, requested);
					true
				}) {
					file::RoutedOpen::Done(opened) => {
						if refused {
							batch.taken = true;
							batch.background |= !batch.preview;
						}
						finish(app, &mut batch, requested, opened);
						continue;
					},
					file::RoutedOpen::File(open, pages, redirected) => {
						work.open = open;
						work.pages = Some(pages);
						if redirected {
							let Some((kept, identified)) = identify(app, batch, work) else {
								return;
							};
							batch = kept;
							let Some(identified) = identified else {
								continue;
							};
							work = identified;
						}
					},
				}
			}
		}
		if !batch.background && !batch.current(app) {
			if batch.preview {
				return;
			}
			batch.background = true;
		}
		let pages = work.pages.unwrap_or_default();
		let opened = if batch.background {
			let path = work.open.file.path.clone();
			let id = file::open_resolved_in_background(app, work.open, pages, batch.context.space);
			if id.is_none() {
				failed(app, &path);
			}
			id
		} else {
			prepare_glimpse(app, &mut batch.source, work.requested);
			file::open_resolved(app, work.open, pages)
		};
		finish(app, &mut batch, work.requested, opened.into());
	}
}

/// Hold a sender only for this path. In particular, a blocked explicit
/// request does not put a later one behind it, and previews replace only
/// previews.
fn identify(app: &mut Tern, mut batch: Batch, mut work: Work) -> Option<(Batch, Option<Work>)> {
	let focus = batch
		.context
		.focus
		.as_ref()
		.map(|at| (at.id, at.dir.as_path()));
	let resolve = file::resolve_job_from(&work.open.file, focus);
	#[cfg(native)]
	if hosts::on_this_machine(work.open.file.host) && !work.open.file.is_note() {
		let (tx, path) = flume::bounded(1);
		let wake = app.service_wake(Capability::FileTree);
		let check_dir = matches!(batch.source, Source::Drop { .. }) && work.pages.is_none();
		let written = check_dir.then(|| work.open.file.path.clone());
		match stencil_thread::blocking::run(stencil_thread::Qos::User, move || {
			// Wake even if the blocking pool catches a worker panic, after
			// dropping its sender so the UI can report the disconnection.
			let _wake = WakeOnDrop(wake);
			let tx = tx;
			if !tx.is_disconnected() {
				let path = if written.is_some_and(|path| path.is_dir()) {
					None
				} else {
					Some(resolve())
				};
				let _ = tx.send(path);
			}
		}) {
			Ok(()) => {
				let preview = batch.preview;
				let pending = Pending { batch, work, path };
				if preview {
					app.tree.opens.preview = Some(pending);
				} else {
					app.tree.opens.explicit.push(pending);
				}
				return None;
			},
			Err(error) => {
				tracing::warn!(%error, "cannot start Files path resolution");
				failed(app, &work.open.file.path);
				batch.taken = true;
				return Some((batch, None));
			},
		}
	}
	work.open.file.path = resolve();
	Some((batch, Some(work)))
}

#[cfg(native)]
struct WakeOnDrop(stencil_thread::Wake);

#[cfg(native)]
impl Drop for WakeOnDrop {
	fn drop(&mut self) {
		self.0.wake();
	}
}

fn failed(app: &mut Tern, path: &Path) {
	stencil_kit::toast_level(
		&mut app.ui,
		stencil_kit::ToastLevel::Error,
		&stencil_i18n::tr!("core.window.could_not_open_the_file"),
		&path.to_string_lossy(),
	);
}

fn prepare_glimpse(app: &mut Tern, source: &mut Source, requested: file::Where) {
	if requested != file::Where::Glimpse {
		return;
	}
	if matches!(source, Source::Tree { .. } | Source::Direct) {
		crate::view::glimpse::set_invoker(app, app.tree.root);
	}
	if let Source::Tree { grow, .. } = source
		&& let Some(from) = grow.take()
	{
		crate::view::glimpse::grow_from(app, from);
	}
}

fn finish(app: &mut Tern, batch: &mut Batch, how: file::Where, opened: file::Opened) {
	batch.taken |= opened != file::Opened::Failed;
	batch.last = opened.block().or(batch.last);
	if batch.background {
		return;
	}
	if opened != file::Opened::Failed {
		app.tree.opens.foreground = batch.ticket;
	}
	if let Source::Tree { focus_editor, .. } = &batch.source {
		match opened.block() {
			Some(id) if *focus_editor && how == file::Where::Glimpse => {
				app.session.focus(id);
				app.render();
			},
			Some(_) if !*focus_editor => super::focus_rows(app),
			_ => {},
		}
	}
	let target = batch.context.target.as_ref().map(|at| at.id);
	batch.context = Context::capture(app, &batch.source, target);
}

#[cfg(all(test, native))]
mod tests {
	use super::*;
	use crate::{
		layout::Dir,
		session::{
			Body, Session,
			file::{FileRef, Open, Where},
			notebook::NotebookBlock,
		},
		settings::Settings,
	};

	fn window() -> Tern {
		Tern::new(Session::new(Settings::default(), std::env::temp_dir(), true))
	}

	// Substitute a controlled completion before the UI can poll the worker.
	fn hold(pending: &mut Pending) -> flume::Sender<Option<PathBuf>> {
		let (tx, rx) = flume::bounded(1);
		pending.path = rx;
		tx
	}

	#[test]
	fn latest_explicit_open_wins_in_either_completion_order() {
		for older_first in [true, false] {
			let mut app = window();
			let shell = app.session.focus_id();
			let [a, b] = ["a.rs", "b.rs"].map(|name| FileRef::local(std::env::temp_dir().join(name)));
			let mut request = |file: &FileRef| {
				start(&mut app, Source::Direct, [Open::new(file.clone(), Where::Tab)].into());
				hold(app.tree.opens.explicit.last_mut().unwrap())
			};
			let (first, second) = (request(&a), request(&b));
			if older_first {
				first.send(Some(a.path.clone())).unwrap();
				poll(&mut app);
				assert_eq!(app.session.focus_id(), shell);
				second.send(Some(b.path.clone())).unwrap();
			} else {
				second.send(Some(b.path.clone())).unwrap();
				poll(&mut app);
				first.send(Some(a.path.clone())).unwrap();
			}
			poll(&mut app);
			assert_eq!(app.session.active_file(), Some(b));
			assert_eq!(app.session.blocks_showing(&a).len(), 1);
		}
	}

	#[test]
	fn filter_keeps_focus_when_a_row_preview_is_pending() {
		let mut app = window();
		super::super::set_open(&mut app, true);
		app.render();
		super::super::focus_rows(&mut app);
		let file = FileRef::local(std::env::temp_dir().join("preview.rs"));
		let source = Source::Tree { focus_editor: false, grow: None };
		start(&mut app, source, [Open::new(file.clone(), Where::Glimpse)].into());
		let tx = hold(app.tree.opens.preview.as_mut().unwrap());
		tx.send(Some(file.path)).unwrap();
		super::super::input::open_filter(&mut app);
		let input = super::super::input_node(&app);
		poll(&mut app);
		assert_eq!(app.ui.focused(), Some(input));
		assert!(app.session.glimpse().is_none());
	}

	#[test]
	fn moved_drop_restarts_identification_and_chains_only_from_the_same_pane() {
		for retarget in [false, true] {
			let mut app = window();
			let shell = app.session.focus_id().unwrap();
			let old = FileRef::local(std::env::temp_dir().join("old"));
			let new = FileRef::local(old.path.with_file_name("new"));
			let opens = ["a.ipynb", "b.rs"]
				.into_iter()
				.map(|name| {
					Open::new(FileRef::local(old.path.join(name)), Where::Split(shell, Dir::Right))
				})
				.collect();
			let drop = Source::Drop {
				next_split: Some(Dir::Right),
				limit:      2,
				finish:     Box::new(|_, taken| assert!(taken)),
			};
			start(&mut app, drop, opens);
			let obsolete = hold(&mut app.tree.opens.explicit[0]);
			obsolete.send(Some(old.path.join("a.ipynb"))).unwrap();
			moved(&mut app, &old, &new);
			assert!(obsolete.is_disconnected());
			let first = &mut app.tree.opens.explicit[0];
			let path = new.path.join("a.ipynb");
			assert_eq!(first.work.open.file.path, path);
			hold(first).send(Some(path.clone())).unwrap();
			poll(&mut app);
			let id = app.session.focus_id().unwrap();
			let second = &mut app.tree.opens.explicit[0];
			let file = FileRef::local(new.path.join("b.rs"));
			assert_eq!(second.work.open.file, file);
			let tx = hold(second);
			if retarget {
				let other = FileRef::local(new.path.join("other.ipynb"));
				app.session
					.open_file(&Open::new(other, Where::Replace(id)))
					.unwrap();
			}
			let block = app.session.pane(id).unwrap().file().unwrap();
			let epoch = block.epoch;
			let notebook = NotebookBlock::new(block.file.path.clone());
			app.session
				.bind_file_body(id, Body::Notebook(Box::new(notebook)));
			viewer_bound(&mut app, id, epoch);
			tx.send(Some(file.path.clone())).unwrap();
			poll(&mut app);
			let opened = app.session.blocks_showing(&file)[0];
			let leaves = app.session.tab().unwrap().root.leaves();
			if retarget {
				assert_eq!(leaves, [shell, id]);
				assert_eq!(app.session.focus_id(), Some(id));
			} else {
				assert_eq!(leaves, [shell, id, opened]);
				assert_eq!(app.session.focus_id(), Some(opened));
			}
		}
	}
}
