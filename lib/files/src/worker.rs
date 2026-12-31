//! The engine's threads for one front end (a window, or one client of a
//! daemon): [`Worker`] takes [`Request`]s and answers with [`Event`]s,
//! waking the front end after each batch.
//!
//! - `files-main` owns the state: the root, the listing cache (what the front
//!   end last saw of each folder, so refreshes go out as deltas), the watcher,
//!   rate limits and the filter index.
//! - `files-list` threads (two) read folders in priority order (a folder the
//!   user opened before a revealed file's ancestors before a hover prefetch
//!   before a restored session), each with its own git exclude matcher, and
//!   resolve blocks' projects.
//! - `files-op` runs file operations one at a time (their undo records must
//!   apply in order) and the folders they touched are re-listed at once,
//!   without waiting for the watcher.
//! - The platform watcher ([`stencil_os::watch::tree`]) reports folders; a
//!   change in a folder the front end hasn't listed re-reads no folder, a
//!   listed one is re-read at most four times a second. Without a live watcher,
//!   listed folders are re-read every 5 s while shown. Hidden for 10 s, the
//!   watcher stops; shown again, listed folders are re-read as deltas. Root
//!   switches keep up to four inactive roots and their watchers for the same
//!   grace period, replaying cached results on rapid switches.
//!
//! Nothing here touches the front end's thread.

use std::{
	cmp::Ordering as CmpOrdering,
	collections::BinaryHeap,
	path::{Path, PathBuf},
	sync::{
		Arc,
		atomic::{AtomicBool, AtomicU64, Ordering},
	},
	thread::JoinHandle,
	time::{Duration, Instant},
};

use flume::RecvTimeoutError;
use parking_lot::{Condvar, Mutex};
use stencil_hash::{HashMap, HashSet};
use stencil_thread::{Builder, Qos, Wake};
use stencil_vcs::{Repo, git::GitRepo};

use crate::{
	index::{Found, Ignore, Indexer, WalkOpts},
	listing::{self, Flags, Kind, Listing},
	ops::{self, Trash},
	proto::{Change, Event, Opts, Prio, RelPath, Request, join, parent, rel_of},
	watch,
};

/// The folders among `listing`'s (`dir`'s entries, `path` on disk) with a
/// `.git` of their own: one probe per folder git does not ignore.
fn nested_dirs(path: &Path, dir: &[u8], listing: &Listing) -> Vec<RelPath> {
	let mut probe = PathBuf::new();
	listing
		.iter()
		.take_while(|e| e.kind.is_dir())
		.filter(|e| e.kind == Kind::Dir && !e.flags.has(Flags::IGNORED))
		.filter(|e| {
			probe.clear();
			probe.push(path);
			probe.push(&*stencil_os::path::from_bytes(e.name));
			probe.push(".git");
			probe.exists()
		})
		.map(|e| child_rel(dir, e.name))
		.collect()
}

/// Most paths a filter index holds.
const INDEX_CAP: usize = 2_000_000;
/// Most paths indexed under a home directory.
const HOME_CAP: usize = 300_000;
/// How long a hidden pane keeps its watcher.
const HIDDEN_GRACE: Duration = Duration::from_secs(10);
/// Most recently shown inactive roots kept warm.
const WARM_ROOTS: usize = 4;
/// A listed folder is re-read at most this often on watcher changes.
const RELIST_GAP: Duration = Duration::from_millis(250);
/// Without a live watcher, listed folders are re-read this often.
const POLL: Duration = Duration::from_secs(5);
/// The filter index is rebuilt when older than this at the next filter.
const INDEX_STALE: Duration = Duration::from_secs(60);
/// An idle filter index is dropped after this.
const INDEX_DROP: Duration = Duration::from_secs(300);

/// How the engine runs.
#[derive(Clone, Debug)]
pub struct Config {
	/// Where trashed files go (the system Trash, or a sandbox headless).
	pub trash:   Trash,
	/// Folder-reading threads.
	pub listers: usize,
	/// Watcher coalescing.
	pub latency: Duration,
	/// Folders whose changes never re-read ignore rules, such as an app's
	/// logs inside a watched tree. Listed folders are still re-read.
	pub quiet:   Vec<PathBuf>,
}

impl Default for Config {
	fn default() -> Self {
		Self {
			trash:   Trash::System,
			listers: 2,
			latency: Duration::from_millis(100),
			quiet:   Vec::new(),
		}
	}
}

/// The engine for one front end; dropping it stops every thread.
pub struct Worker {
	/// Into `files-main`.
	tx:   flume::Sender<Msg>,
	/// Out of `files-main`.
	rx:   flume::Receiver<Event>,
	/// `files-main`, joined on drop.
	main: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for Worker {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.write_str("Worker")
	}
}

impl Worker {
	/// Starts the engine; `wake` runs (on an engine thread) whenever events
	/// are ready.
	///
	/// # Errors
	/// A thread couldn't be spawned.
	pub fn start(config: Config, wake: Wake) -> std::io::Result<Self> {
		let (tx, inbox) = flume::unbounded();
		let (out, rx) = flume::unbounded();
		let loop_tx = tx.clone();
		let state = Main::new(config, loop_tx, out, wake);
		let main = Builder::new("files-main", Qos::User).spawn(move || state.run(&inbox))?;
		Ok(Self { tx, rx, main: Some(main) })
	}

	/// Sends a request.
	pub fn send(&self, request: Request) {
		let _ = self.tx.send(Msg::Req(request));
	}

	/// The next event, if one is ready.
	pub fn try_recv(&self) -> Option<Event> {
		self.rx.try_recv().ok()
	}
}

impl Drop for Worker {
	fn drop(&mut self) {
		let _ = self.tx.send(Msg::Quit);
		if let Some(main) = self.main.take() {
			let _ = main.join();
		}
	}
}

/// Into `files-main`.
enum Msg {
	/// From the front end.
	Req(Request),
	/// A folder was read.
	Listed {
		/// The root it belongs to.
		session: u64,
		/// The folder.
		dir:     RelPath,
		/// Its entries or the error.
		result:  Result<Listing, String>,
		/// Its folders with a checkout of their own ([`nested_dirs`]).
		nested:  Vec<RelPath>,
	},
	/// A project was resolved.
	Resolved {
		/// Asked about.
		dir:  PathBuf,
		/// Its workspace root.
		root: PathBuf,
	},
	/// The watcher's batch.
	Watch {
		/// The root it belongs to.
		session: u64,
		/// What changed.
		events:  Vec<watch::Event>,
	},
	/// Filter results.
	Found {
		/// The root it belongs to.
		session: u64,
		/// The results.
		found:   Found,
	},
	/// An operation finished.
	OpDone {
		/// The root it belongs to.
		session: u64,
		/// The request's id.
		id:      u32,
		/// What happened.
		outcome: ops::Outcome,
	},
	/// Stop.
	Quit,
}

/// The root's repository as the listers use it.
#[derive(Clone)]
struct RepoCtx {
	/// The repository.
	git:    Arc<GitRepo>,
	/// The root's path inside the repository (`a/b/`, or empty).
	prefix: Vec<u8>,
}

/// Finds the root's repository and its path within that repository.
fn repo_context(path: &Path) -> Option<RepoCtx> {
	let Ok(Some(Repo::Git(git))) = stencil_vcs::detect(path) else {
		return None;
	};
	let mut prefix = rel_of(git.root(), path)?;
	if !prefix.is_empty() {
		prefix.push(b'/');
	}
	Some(RepoCtx { git, prefix })
}

/// A folder-reading job.
struct Job {
	/// Urgency.
	prio: Prio,
	/// Arrival order (FIFO within a priority).
	seq:  u64,
	/// What to do.
	kind: JobKind,
}

/// What a lister does.
enum JobKind {
	/// Read a folder.
	List {
		/// The root it belongs to.
		session:        u64,
		/// The folder, relative.
		dir:            RelPath,
		/// The folder, absolute.
		path:           PathBuf,
		/// The folder itself is ignored.
		parent_ignored: bool,
		/// The folder is a symlink (checked for loops).
		link:           bool,
		/// The root, for loop checks.
		root:           PathBuf,
		/// The repository, for excludes.
		repo:           Option<RepoCtx>,
		/// Nearest nested checkout and its prefix length in tree-relative paths.
		nested:         Option<(PathBuf, usize)>,
		/// Exclude matchers older than this are rebuilt (a `.gitignore`
		/// changed).
		excludes:       u64,
		/// Whether to collect per-entry metadata (`size`, `mtime`, `btime`,
		/// `mode`).
		metadata:       bool,
	},
	/// Find a directory's project.
	Resolve(PathBuf),
	/// Run an operation.
	Op {
		/// The root it belongs to.
		session: u64,
		/// The request's id.
		id:      u32,
		/// What to do.
		change:  Change,
	},
}

impl PartialEq for Job {
	fn eq(&self, other: &Self) -> bool {
		self.cmp(other) == CmpOrdering::Equal
	}
}

impl Eq for Job {}

impl PartialOrd for Job {
	fn partial_cmp(&self, other: &Self) -> Option<CmpOrdering> {
		Some(self.cmp(other))
	}
}

impl Ord for Job {
	/// The max-heap pops the most urgent, oldest job first.
	fn cmp(&self, other: &Self) -> CmpOrdering {
		other
			.prio
			.cmp(&self.prio)
			.then_with(|| other.seq.cmp(&self.seq))
	}
}

/// The listers' shared queue.
struct Queue {
	/// Pending jobs.
	jobs:  Mutex<BinaryHeap<Job>>,
	/// Signals new jobs.
	ready: Condvar,
	/// Tells the listers to exit.
	quit:  AtomicBool,
}

impl Queue {
	/// Queues a job.
	fn push(&self, job: Job) {
		self.jobs.lock().push(job);
		self.ready.notify_one();
	}

	/// Waits for the next job; `None` once quitting.
	fn pop(&self) -> Option<Job> {
		let mut jobs = self.jobs.lock();
		loop {
			if self.quit.load(Ordering::Relaxed) {
				return None;
			}
			if let Some(job) = jobs.pop() {
				return Some(job);
			}
			self.ready.wait(&mut jobs);
		}
	}
}

/// A lister thread: reads folders with its own exclude matcher.
fn lister(queue: &Queue, tx: &flume::Sender<Msg>) {
	tracing::debug!("lister thread started");
	let mut excludes: Option<(PathBuf, u64, stencil_vcs::git::Excludes)> = None;
	let mut path_buf = Vec::new();
	while let Some(job) = queue.pop() {
		let msg = match job.kind {
			JobKind::List {
				session,
				dir,
				path,
				parent_ignored,
				link,
				root,
				repo,
				nested,
				excludes: generation,
				metadata,
			} => {
				let result = if link && is_loop(&root, &path) {
					Err(crate::proto::LIST_LOOP.to_owned())
				} else {
					let nested = nested.and_then(|(at, strip)| {
						let git = GitRepo::discover(&at).ok()??;
						(git.root() == at.as_path()).then_some((git, strip))
					});
					let repository = nested
						.as_ref()
						.map(|(git, strip)| (git, b"".as_slice(), *strip))
						.or_else(|| {
							repo
								.as_ref()
								.map(|r| (r.git.as_ref(), r.prefix.as_slice(), 0))
						});
					let matcher = repository.and_then(|(git, prefix, strip)| {
						let fresh = excludes
							.as_ref()
							.is_some_and(|(at, g, _)| at == git.root() && *g >= generation);
						if !fresh {
							excludes = git
								.excludes()
								.ok()
								.map(|e| (git.root().to_path_buf(), generation, e));
						}
						excludes.as_mut().map(|(_, _, e)| (e, prefix, strip))
					});
					let reader = if metadata {
						listing::read_meta
					} else {
						listing::read
					};
					match matcher {
						Some((ex, prefix, strip)) => {
							reader(&path, &dir, parent_ignored, &mut |rel, is_dir| {
								path_buf.clear();
								path_buf.extend_from_slice(prefix);
								path_buf.extend_from_slice(&rel[strip..]);
								ex.is_ignored(&path_buf, is_dir)
							})
						},
						None => reader(&path, &dir, parent_ignored, &mut |_, _| false),
					}
					.map_err(|e| io_message(&e))
				};
				let nested = result
					.as_ref()
					.map(|listing| nested_dirs(&path, &dir, listing))
					.unwrap_or_default();
				Msg::Listed { session, dir, result, nested }
			},
			JobKind::Resolve(dir) => {
				let root = project_root(&dir);
				Msg::Resolved { dir, root }
			},
			JobKind::Op { .. } => continue,
		};
		if tx.send(msg).is_err() {
			return;
		}
	}
	tracing::debug!("lister thread done");
}

/// Whether symlinked folder `path` points at one of its own ancestors (or
/// the root's).
fn is_loop(root: &Path, path: &Path) -> bool {
	let (Ok(target), Some(parent)) = (std::fs::canonicalize(path), path.parent()) else {
		return false;
	};
	let parent = std::fs::canonicalize(parent).unwrap_or_else(|_| parent.to_path_buf());
	let root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
	parent.starts_with(&target) || root.starts_with(&target)
}

/// The workspace root of `dir` (git or jj), else `dir`.
pub fn project_root(dir: &Path) -> PathBuf {
	match stencil_vcs::detect_for_display(dir) {
		Ok(Some(Repo::Git(repo))) => repo.root().to_path_buf(),
		Ok(Some(Repo::Jj(ws))) => ws.root().to_path_buf(),
		_ => dir.to_path_buf(),
	}
}

/// A listing protocol error without the numeric OS error suffix.
pub fn io_message(e: &std::io::Error) -> String {
	match e.kind() {
		std::io::ErrorKind::PermissionDenied => crate::proto::LIST_PERMISSION_DENIED.to_owned(),
		std::io::ErrorKind::NotFound => crate::proto::LIST_NOT_FOUND.to_owned(),
		std::io::ErrorKind::NotADirectory => crate::proto::LIST_NOT_A_FOLDER.to_owned(),
		_ => {
			let text = e.to_string();
			match text.find(" (os error") {
				Some(at) => text[..at].to_owned(),
				None => text,
			}
		},
	}
}

/// The open root's state.
struct Root {
	/// Tags jobs and results for this root.
	session:             u64,
	/// The root folder.
	path:                PathBuf,
	/// Opening failure, replayed when reactivated.
	error:               Option<String>,
	/// Index options when this root was last active.
	opts:                Opts,
	/// Its repository, if any.
	repo:                Option<RepoCtx>,
	/// Watcher changes may have created, removed or retargeted its checkout.
	repo_dirty:          bool,
	/// The configured quiet folders strictly inside the root, relative to it.
	quiet:               Vec<RelPath>,
	/// What the front end last saw of each listed folder.
	cache:               HashMap<RelPath, Listing>,
	/// Cached folders replayable once after a warm activation.
	replay:              HashSet<RelPath>,
	/// Folders being read, and whether the front end asked (a full listing
	/// goes out) or the watcher did (a delta).
	reading:             HashMap<RelPath, bool>,
	/// Folders to re-read, and when.
	due:                 HashMap<RelPath, Instant>,
	/// When each folder was last read.
	last_read:           HashMap<RelPath, Instant>,
	/// The watcher.
	watch:               Option<watch::TreeWatch>,
	/// Whether the listing watcher is live.
	live:                bool,
	/// Nested checkouts seen in listings (for their own ignore rules).
	nested:              HashSet<RelPath>,
	/// The filter index.
	index:               Option<Indexer>,
	/// When the filter was last used.
	index_used:          Instant,
	/// A rescan made the index stale.
	index_dirty:         bool,
	/// Exclude matchers older than this are rebuilt.
	excludes_generation: u64,
	/// The last poll without a live watcher.
	polled:              Instant,
}

/// An inactive root. Its watcher only records invalidations; no timer runs
/// its reads or index work.
struct WarmRoot {
	at:   Instant,
	root: Root,
}

/// `files-main`.
struct Main {
	/// Configuration.
	config:     Config,
	/// Messages to itself (from listers, the watcher and ops).
	tx:         flume::Sender<Msg>,
	/// Events out.
	out:        flume::Sender<Event>,
	/// Wakes the front end.
	wake:       Wake,
	/// Wake pending.
	dirty:      bool,
	/// The listers' queue.
	queue:      Arc<Queue>,
	/// Lister threads.
	listers:    Vec<JoinHandle<()>>,
	/// Job order.
	seq:        u64,
	/// Root sessions.
	sessions:   u64,
	/// The open root.
	root:       Option<Root>,
	/// Recently active roots, oldest first.
	warm:       Vec<WarmRoot>,
	/// Applying an inactive root's background result: don't publish its events.
	silent:     bool,
	/// Options.
	opts:       Opts,
	/// The pane shows.
	shown:      bool,
	/// Since when it is hidden.
	hidden_at:  Option<Instant>,
	/// Resolved projects.
	projects:   HashMap<PathBuf, PathBuf>,
	/// Into `files-op`.
	ops:        Option<flume::Sender<Job>>,
	/// Shared exclude generation.
	generation: Arc<AtomicU64>,
	/// Polling instead of watching ([`Request::Watch`]).
	polling:    bool,
}

impl Main {
	fn new(config: Config, tx: flume::Sender<Msg>, out: flume::Sender<Event>, wake: Wake) -> Self {
		Self {
			config,
			tx,
			out,
			wake,
			dirty: false,
			queue: Arc::new(Queue {
				jobs:  Mutex::new(BinaryHeap::new()),
				ready: Condvar::new(),
				quit:  AtomicBool::new(false),
			}),
			listers: Vec::new(),
			seq: 0,
			sessions: 0,
			root: None,
			warm: Vec::new(),
			silent: false,
			opts: Opts::default(),
			shown: true,
			hidden_at: None,
			projects: HashMap::default(),
			ops: None,
			generation: Arc::new(AtomicU64::new(0)),
			polling: false,
		}
	}

	/// The loop: messages, then due timers, then one wake.
	fn run(mut self, inbox: &flume::Receiver<Msg>) {
		loop {
			let timeout = self
				.next_deadline()
				.map(|at| at.saturating_duration_since(Instant::now()));
			let msg = match timeout {
				Some(t) => inbox.recv_timeout(t),
				None => inbox.recv().map_err(|_| RecvTimeoutError::Disconnected),
			};
			match msg {
				Ok(Msg::Quit) | Err(RecvTimeoutError::Disconnected) => {
					break;
				},
				Ok(msg) => {
					self.handle(msg);
					while let Ok(msg) = inbox.try_recv() {
						if matches!(msg, Msg::Quit) {
							self.stop();
							return;
						}
						self.handle(msg);
					}
				},
				Err(RecvTimeoutError::Timeout) => {},
			}
			self.timers();
			if std::mem::take(&mut self.dirty) {
				self.wake.wake();
			}
		}
		self.stop();
	}

	/// Stops the threads.
	fn stop(&mut self) {
		self.queue.quit.store(true, Ordering::Relaxed);
		self.queue.ready.notify_all();
		self.root = None;
		self.warm.clear();
		for lister in self.listers.drain(..) {
			let _ = lister.join();
		}
	}

	/// Sends an event.
	fn emit(&mut self, event: Event) {
		if self.silent && !matches!(event, Event::OpDone { .. }) {
			return;
		}
		let _ = self.out.send(event);
		self.dirty = true;
	}

	/// Queues a lister job (starting the listers on first use).
	fn push(&mut self, prio: Prio, kind: JobKind) {
		if self.listers.is_empty() {
			for i in 0..self.config.listers.max(1) {
				let (queue, tx) = (Arc::clone(&self.queue), self.tx.clone());
				// Listers block on folder reads and keep the queue's priority
				// order: dedicated threads, not the pool.
				match Builder::new(format!("files-list-{i}"), Qos::User)
					.spawn(move || lister(&queue, &tx))
				{
					Ok(handle) => self.listers.push(handle),
					Err(error) => {
						tracing::warn!(error = %error, "cannot spawn a files-list thread");
					},
				}
			}
		}
		self.seq += 1;
		self.queue.push(Job { prio, seq: self.seq, kind });
	}

	fn handle(&mut self, msg: Msg) {
		let session = match &msg {
			Msg::Listed { session, .. }
			| Msg::Watch { session, .. }
			| Msg::Found { session, .. }
			| Msg::OpDone { session, .. } => Some(*session),
			_ => None,
		};
		if let Some(session) = session
			&& self.root.as_ref().is_none_or(|r| r.session != session)
			&& let Some(i) = self.warm.iter().position(|r| r.root.session == session)
		{
			// Existing handlers maintain the same invalidation and in-flight
			// bookkeeping for warm roots, but only the active root emits UI data.
			let WarmRoot { at, root } = self.warm.remove(i);
			let active = self.root.replace(root);
			self.silent = true;
			self.handle(msg);
			self.silent = false;
			let root = self.root.take().expect("warm result keeps its root");
			self.warm.insert(i, WarmRoot { at, root });
			self.root = active;
			return;
		}
		match msg {
			Msg::Req(request) => self.request(request),
			Msg::Listed { session, dir, result, nested } => {
				self.listed(session, dir, result, nested);
			},
			Msg::Resolved { dir, root } => {
				self.projects.insert(dir.clone(), root.clone());
				self.emit(Event::Resolved { dir, root });
			},
			Msg::Watch { session, events } => self.watched(session, events),
			Msg::Found { session, found } => {
				if self.root.as_ref().is_some_and(|r| r.session == session) {
					self.emit(Event::Matches {
						generation: found.generation,
						items:      found.items,
						total:      found.total,
						indexed:    found.indexed,
						done:       found.done,
						ms:         found.ms,
					});
				}
			},
			Msg::OpDone { session, id, outcome } => {
				if let Some(root) = self.root.as_mut().filter(|r| r.session == session) {
					let now = Instant::now();
					for dir in &outcome.touched {
						if let Some(rel) = rel_of(&root.path, dir)
							&& root.cache.contains_key(&rel)
						{
							root.due.insert(rel, now);
						}
					}
				}
				self.emit(Event::OpDone { id, outcome });
			},
			Msg::Quit => {},
		}
	}

	fn request(&mut self, request: Request) {
		match request {
			Request::Resolve { dir } => {
				if let Some(root) = self.projects.get(&dir).cloned() {
					self.emit(Event::Resolved { dir, root });
				} else {
					self.push(Prio::Visible, JobKind::Resolve(dir));
				}
			},
			Request::Open { root, opts } => self.open(root, opts),
			Request::List { dir, prio } => self.list(dir, prio, true),
			Request::Forget { dir } => {
				if let Some(root) = self.root.as_mut() {
					root.cache.retain(|d, _| !under(d, &dir));
					root.due.retain(|d, _| !under(d, &dir));
					if let Some(watch) = &root.watch
						&& !watch.recursive()
					{
						watch.remove(&join(&root.path, &dir));
					}
					root.nested.retain(|d| !under(d, &dir));
				}
			},
			Request::Filter { generation, query } => self.filter(generation, query),
			Request::Op { id, change } => {
				let Some(session) = self.root.as_ref().map(|r| r.session) else {
					return;
				};
				self.op(Job {
					prio: Prio::Visible,
					seq:  0,
					kind: JobKind::Op { session, id, change },
				});
			},
			Request::SetOpts(opts) => {
				let reindex =
					opts.hidden != self.opts.hidden || opts.search_ignored != self.opts.search_ignored;
				let relist = opts.metadata && !self.opts.metadata;
				self.opts = opts;
				if let Some(root) = self.root.as_mut() {
					if reindex {
						root.index = None;
					}
					if relist {
						let now = Instant::now();
						for dir in root.cache.keys() {
							root.due.entry(dir.clone()).or_insert(now);
						}
					}
				}
			},
			Request::Shown(on) => self.shown(on),
			Request::Watch(on) => {
				self.polling = !on;
				if !on {
					for warm in &mut self.warm {
						warm.root.watch = None;
						warm.root.live = false;
					}
				}
				if let Some(root) = self.root.as_mut() {
					if !on {
						root.watch = None;
						root.live = false;
					}
					root.polled = Instant::now();
				}
				if on {
					if self.shown {
						self.start_watch();
					}
				} else {
					self.emit(Event::Live(false));
				}
			},
			Request::Close => {
				self.root = None;
				self.warm.clear();
			},
		}
	}

	/// Opens `path` as the root.
	fn open(&mut self, path: PathBuf, opts: Opts) {
		let old_opts = self.opts;
		self.opts = opts;
		let now = Instant::now();
		self.evict_warm(now);
		if let Some(mut old) = self.root.take()
			&& old.error.is_none()
		{
			old.opts = old_opts;
			self.warm.push(WarmRoot { at: now, root: old });
		}
		if let Some(i) = self.warm.iter().position(|r| r.root.path == path) {
			let mut root = self.warm.remove(i).root;
			if root.opts != opts {
				if root.opts.hidden != opts.hidden || root.opts.search_ignored != opts.search_ignored {
					root.index = None;
				}
				if opts.metadata && !root.opts.metadata {
					for dir in root.cache.keys() {
						root.due.entry(dir.clone()).or_insert(now);
					}
				}
				root.opts = opts;
			}
			root.replay = root.cache.keys().cloned().collect();
			let watched = root.watch.as_ref().is_some_and(|w| w.live());
			let stale = !watched && now >= root.polled + POLL;
			if stale {
				for dir in root.cache.keys() {
					root.due.entry(dir.clone()).or_insert(now);
				}
				root.index_dirty = true;
			}
			if stale || root.repo_dirty {
				let repo = repo_context(&root.path);
				if root.repo.as_ref().map(|r| r.git.root()) != repo.as_ref().map(|r| r.git.root()) {
					// A different checkout needs a new generation: pending reads
					// from the old repository must not populate the replacement.
					drop(root);
					self.open(path, opts);
					return;
				}
				root.repo = repo;
				root.repo_dirty = false;
				root.excludes_generation = self.generation.fetch_add(1, Ordering::Relaxed) + 1;
				root.index = None;
				for dir in root.cache.keys() {
					root.due.entry(dir.clone()).or_insert(now);
				}
			}
			let repo = root.repo.as_ref().map(|r| r.git.root().to_path_buf());
			let error = root.error.clone();
			self.root = Some(root);
			self.emit(Event::Opened { root: path, repo, error });
			self.emit(Event::Live(self.root.as_ref().is_some_and(|r| r.live)));
			if self.shown {
				self.start_watch();
			}
			self.evict_warm(now);
			return;
		}
		self.evict_warm(now);
		self.sessions += 1;
		let session = self.sessions;
		let error = match std::fs::metadata(&path) {
			Ok(m) if m.is_dir() => None,
			Ok(_) => Some(crate::proto::LIST_NOT_A_FOLDER.to_owned()),
			Err(e) => Some(io_message(&e)),
		};
		let repo = repo_context(&path);
		let quiet = quiet_in(&path, &self.config.quiet);
		let now = Instant::now();
		self.root = Some(Root {
			session,
			path: path.clone(),
			error: error.clone(),
			opts,
			repo: repo.clone(),
			repo_dirty: false,
			quiet,
			cache: HashMap::default(),
			replay: HashSet::default(),
			reading: HashMap::default(),
			due: HashMap::default(),
			last_read: HashMap::default(),
			watch: None,
			live: true,
			nested: HashSet::default(),
			index: None,
			index_used: now,
			index_dirty: false,
			excludes_generation: self.generation.load(Ordering::Relaxed),
			polled: now,
		});
		self.emit(Event::Opened {
			root:  path,
			repo:  repo.map(|r| r.git.root().to_path_buf()),
			error: error.clone(),
		});
		if error.is_none() {
			if self.polling {
				if let Some(root) = self.root.as_mut() {
					root.live = false;
				}
				self.emit(Event::Live(false));
			} else if self.shown {
				self.start_watch();
			}
		}
	}

	/// Evicts idle roots without waiting for another tab switch.
	fn evict_warm(&mut self, now: Instant) {
		self.warm.retain(|r| now < r.at + HIDDEN_GRACE);
		let excess = self.warm.len().saturating_sub(WARM_ROOTS);
		self.warm.drain(..excess);
	}

	/// Starts the root's watcher.
	fn start_watch(&mut self) {
		let Some(root) = self.root.as_mut() else {
			return;
		};
		if root.watch.is_some() || self.polling {
			return;
		}
		let (tx, session) = (self.tx.clone(), root.session);
		let sink = move |events| {
			let _ = tx.send(Msg::Watch { session, events });
		};
		match watch::tree(&root.path, self.config.latency, sink) {
			Ok(w) => {
				if !w.recursive() {
					for dir in root.cache.keys() {
						w.add(&join(&root.path, dir));
					}
				}
				root.watch = Some(w);
				if !root.live {
					root.live = true;
					self.emit(Event::Live(true));
				}
			},
			Err(error) => {
				tracing::warn!(
					root = %root.path.display(),
					error = %error,
					"cannot watch the tree; polling instead"
				);
				if root.live {
					root.live = false;
					self.emit(Event::Live(false));
				}
			},
		}
	}

	/// Reads folder `dir` (`asked`: the front end wants a full listing).
	fn list(&mut self, dir: RelPath, prio: Prio, asked: bool) {
		let Some(root) = self.root.as_mut() else {
			return;
		};
		// Opened asks the front end to refill its kept rows. A live, unchanged
		// recent listing needs only replay, not filesystem I/O.
		let replay = asked && root.replay.remove(&dir);
		if replay
			&& !root.due.contains_key(&dir)
			&& !root.reading.contains_key(&dir)
			&& (root.watch.as_ref().is_some_and(|w| w.live())
				|| root
					.last_read
					.get(&dir)
					.is_some_and(|at| Instant::now() < *at + POLL))
			&& let Some(listing) = root.cache.get(&dir).cloned()
		{
			self.emit(Event::Listed { dir, listing });
			return;
		}
		if let Some(wants) = root.reading.get_mut(&dir) {
			*wants |= asked;
			return;
		}
		root.reading.insert(dir.clone(), asked);
		root.due.remove(&dir);
		let (parent_ignored, link) = entry_facts(&root.cache, &dir);
		// Inside a nested checkout its own rules say what is ignored.
		let mut at = dir.as_slice();
		let nested = loop {
			if at.is_empty() {
				break None;
			}
			if root.nested.contains(at) {
				break Some((join(&root.path, at), at.len() + 1));
			}
			at = parent(at);
		};
		let kind = JobKind::List {
			session: root.session,
			path: join(&root.path, &dir),
			dir,
			parent_ignored,
			link,
			root: root.path.clone(),
			repo: root.repo.clone(),
			nested,
			excludes: root.excludes_generation,
			metadata: self.opts.metadata,
		};
		self.push(prio, kind);
	}

	/// A folder was read.
	fn listed(
		&mut self,
		session: u64,
		dir: RelPath,
		result: Result<Listing, String>,
		nested: Vec<RelPath>,
	) {
		let Some(root) = self.root.as_mut().filter(|r| r.session == session) else {
			return;
		};
		let asked = root.reading.remove(&dir).unwrap_or(false);
		let now = Instant::now();
		root.last_read.insert(dir.clone(), now);
		// A listed nested checkout supplies its own ignore rules.
		root.nested.retain(|d| parent(d) != dir.as_slice());
		root.nested.extend(nested);
		// Changes seen while it was read wait for the next read, a gap away.
		if let Some(at) = root.due.get_mut(&dir) {
			*at = (*at).max(now + RELIST_GAP);
		}
		match result {
			Ok(listing) => {
				let old = root.cache.get(&dir);
				// The read may still have discovered a nested checkout or queued
				// another refresh above. An explicit request always gets a reply.
				if old == Some(&listing) {
					if asked {
						self.emit(Event::Listed { dir, listing });
					}
					return;
				}
				let mut gone = Vec::new();
				let event = if let Some(old) = old.filter(|_| !asked) {
					let (added, removed) = old.diff(&listing);
					// The merge already identified every vanished folder.
					for (name, is_dir) in &removed {
						if *is_dir {
							gone.push(child_rel(&dir, name));
						}
					}
					Event::Delta { dir: dir.clone(), added, removed }
				} else {
					if let Some(old) = old {
						gone.extend(
							old.iter()
								.take_while(|e| e.kind.is_dir())
								.filter(|e| listing.find(e.name, true).is_none())
								.map(|e| child_rel(&dir, e.name)),
						);
					} else if let Some(watch) = &root.watch
						&& !watch.recursive()
					{
						watch.add(&join(&root.path, &dir));
					}
					Event::Listed { dir: dir.clone(), listing: listing.clone() }
				};
				for g in gone {
					root.cache.retain(|d, _| !under(d, &g));
					root.nested.retain(|d| !under(d, &g));
				}
				root.cache.insert(dir, listing);
				self.emit(event);
			},
			Err(error) => {
				root.cache.remove(&dir);
				self.emit(Event::Failed { dir, error });
			},
		}
	}

	/// The watcher's batch: listed folders are re-read (rate-limited).
	fn watched(&mut self, session: u64, events: Vec<watch::Event>) {
		tracing::trace!(count = events.len(), "watcher batch");
		let Some(root) = self.root.as_mut().filter(|r| r.session == session) else {
			return;
		};
		let now = Instant::now();
		let mut rules = false;
		for event in events {
			let (path, rescan) = match event {
				watch::Event::Dir(p) | watch::Event::File(p) | watch::Event::Removed(p) => (p, false),
				watch::Event::Rescan(p) => (p, true),
			};
			let Some(rel) = rel_of(&root.path, &path) else {
				// The root itself moved or went away: re-read it.
				if root.path.starts_with(&path) {
					root.due.insert(Vec::new(), now);
				}
				continue;
			};
			root.repo_dirty |= rel.is_empty() || rel == b".git" || rescan;
			if rel == b".git" || rel.starts_with(b".git/") {
				continue;
			}
			if rescan {
				root.index_dirty = true;
				for dir in root.cache.keys() {
					if under(dir, &rel) {
						root.due.entry(dir.clone()).or_insert(now);
					}
				}
				continue;
			}
			if root.cache.contains_key(&rel) {
				let at = root
					.last_read
					.get(&rel)
					.map_or(now, |t| (*t + RELIST_GAP).max(now));
				root.due.entry(rel.clone()).or_insert(at);
			}
			if root.quiet.iter().any(|q| under(&rel, q)) {
				continue;
			}
			rules |= touches_gitignore(root.cache.get(&rel));
		}
		if rules && let Some(root) = self.root.as_mut() {
			// A `.gitignore` may have changed: every listed folder's ignored
			// flags are re-read with fresh matchers.
			root.excludes_generation = self.generation.fetch_add(1, Ordering::Relaxed) + 1;
			for dir in root.cache.keys() {
				root.due.entry(dir.clone()).or_insert(now);
			}
		}
	}

	/// Runs an operation on `files-op`.
	fn op(&mut self, job: Job) {
		if self.ops.is_none() {
			let (tx, rx) = flume::unbounded::<Job>();
			let (back, trash) = (self.tx.clone(), self.config.trash.clone());
			let spawned = Builder::new("files-op", Qos::User).spawn(move || {
				tracing::debug!("op thread started");
				while let Ok(job) = rx.recv() {
					let JobKind::Op { session, id, change } = job.kind else {
						continue;
					};
					let outcome = match &change {
						Change::Run(op) => ops::run(op, &trash),
						Change::Revert(record) => ops::revert(record, &trash),
					};
					if back.send(Msg::OpDone { session, id, outcome }).is_err() {
						return;
					}
				}
				tracing::debug!("op thread done");
			});
			if let Err(error) = spawned {
				tracing::error!(error = %error, "cannot spawn the files-op thread");
				return;
			}
			self.ops = Some(tx);
		}
		if let Some(ops) = &self.ops {
			let _ = ops.send(job);
		}
	}

	/// Filters by `query` (building the index on first use).
	fn filter(&mut self, generation: u32, query: String) {
		let opts = self.opts;
		let Some(root) = self.root.as_mut() else {
			return;
		};
		root.index_used = Instant::now();
		let stale = root.index.as_ref().is_some_and(|ix| {
			root.index_dirty || ix.built_at().is_some_and(|at| at.elapsed() > INDEX_STALE)
		});
		if query.is_empty() {
			if let Some(ix) = &root.index {
				ix.query(generation, query);
			}
			return;
		}
		if root.index.is_none() || stale {
			if refuses_index(&root.path) {
				self.emit(Event::Matches {
					generation,
					items: Vec::new(),
					total: 0,
					indexed: 0,
					done: true,
					ms: 0.0,
				});
				return;
			}
			root.index_dirty = false;
			let home = stencil_os::user::home();
			let cap = if home.as_ref() == Some(&root.path) {
				HOME_CAP
			} else {
				INDEX_CAP
			};
			let repo = root.repo.clone();
			let ignore = move || -> Ignore {
				match repo
					.as_ref()
					.and_then(|r| r.git.excludes().ok().map(|e| (e, r.prefix.clone())))
				{
					Some((mut ex, prefix)) => {
						let mut buf = Vec::new();
						Box::new(move |rel: &[u8], is_dir: bool| {
							buf.clear();
							buf.extend_from_slice(&prefix);
							buf.extend_from_slice(rel);
							ex.is_ignored(&buf, is_dir)
						})
					},
					None => Box::new(|_: &[u8], _: bool| false),
				}
			};
			let (tx, session) = (self.tx.clone(), root.session);
			let walk = WalkOpts { hidden: opts.hidden, search_ignored: opts.search_ignored, cap };
			root.index = Some(Indexer::start(root.path.clone(), walk, ignore, move |found| {
				let _ = tx.send(Msg::Found { session, found });
			}));
		}
		if let Some(ix) = &root.index {
			ix.query(generation, query);
		}
	}

	/// The pane showed or hid.
	fn shown(&mut self, on: bool) {
		if on == self.shown {
			return;
		}
		self.shown = on;
		if on {
			self.hidden_at = None;
			let had_watch = self
				.root
				.as_ref()
				.is_some_and(|r| r.watch.as_ref().is_some_and(|w| w.live()));
			self.start_watch();
			let now = Instant::now();
			if !had_watch
				&& let Some(root) = self.root.as_mut()
				&& now >= root.polled + POLL
			{
				for dir in root.cache.keys() {
					root.due.insert(dir.clone(), now);
				}
			}
		} else {
			self.hidden_at = Some(Instant::now());
		}
	}

	/// The next timer.
	fn next_deadline(&self) -> Option<Instant> {
		let expiry = self.warm.iter().map(|r| r.at + HIDDEN_GRACE).min();
		let Some(root) = self.root.as_ref() else {
			return expiry;
		};
		let mut next = if self.shown {
			root
				.due
				.iter()
				.filter(|(d, _)| !root.reading.contains_key(*d))
				.map(|(_, at)| *at)
				.min()
		} else {
			None
		};
		let mut take = |at: Option<Instant>| {
			if let Some(at) = at {
				next = Some(next.map_or(at, |n| n.min(at)));
			}
		};
		take(expiry);
		take(
			self
				.hidden_at
				.map(|at| at + HIDDEN_GRACE)
				.filter(|_| root.watch.is_some()),
		);
		if self.shown && !root.live && !root.cache.is_empty() {
			take(Some(root.polled + POLL));
		}
		take(root.index.as_ref().map(|_| root.index_used + INDEX_DROP));
		next
	}

	/// Fires due timers.
	fn timers(&mut self) {
		let now = Instant::now();
		self.evict_warm(now);
		if let (Some(at), Some(root)) = (self.hidden_at, self.root.as_mut())
			&& now >= at + HIDDEN_GRACE
		{
			root.watch = None;
		}
		let Some(root) = self.root.as_mut() else {
			return;
		};
		if root.watch.as_ref().is_some_and(|w| !w.live()) && root.live {
			root.live = false;
			self.emit(Event::Live(false));
		}
		let Some(root) = self.root.as_mut() else {
			return;
		};
		if self.shown && !root.live && now >= root.polled + POLL {
			root.polled = now;
			for dir in root.cache.keys() {
				root.due.entry(dir.clone()).or_insert(now);
			}
		}
		if root.index.is_some() && now >= root.index_used + INDEX_DROP {
			root.index = None;
		}
		if !self.shown {
			return;
		}
		// A folder being read stays due: what changed after the read began
		// may be missing from it.
		let due: Vec<RelPath> = root
			.due
			.iter()
			.filter(|(d, at)| **at <= now && !root.reading.contains_key(*d))
			.map(|(d, _)| d.clone())
			.collect();
		for dir in due {
			let known = self
				.root
				.as_ref()
				.is_some_and(|r| r.cache.contains_key(&dir) || dir.is_empty());
			if let Some(root) = self.root.as_mut() {
				root.due.remove(&dir);
			}
			if known {
				self.list(dir, Prio::Visible, false);
			}
		}
	}
}

/// Whether `dir` is `top` or inside it.
fn under(dir: &[u8], top: &[u8]) -> bool {
	top.is_empty() || dir == top || (dir.starts_with(top) && dir.get(top.len()) == Some(&b'/'))
}

/// The folders of `quiet` strictly inside `root`, relative to it. Both sides
/// are resolved on disk so different spellings (`/var` and `/private/var`, a
/// `\\?\` prefix, letter case) still meet; a folder not made yet resolves
/// through its parent.
fn quiet_in(root: &Path, quiet: &[PathBuf]) -> Vec<RelPath> {
	if quiet.is_empty() {
		return Vec::new();
	}
	let Ok(root) = std::fs::canonicalize(root) else {
		return Vec::new();
	};
	let resolve = |path: &Path| {
		std::fs::canonicalize(path).ok().or_else(|| {
			let parent = std::fs::canonicalize(path.parent()?).ok()?;
			Some(parent.join(path.file_name()?))
		})
	};
	quiet
		.iter()
		.filter_map(|q| rel_of(&root, &resolve(q)?))
		.filter(|rel| !rel.is_empty())
		.collect()
}

/// `dir/name`.
fn child_rel(dir: &[u8], name: &[u8]) -> RelPath {
	let mut out = Vec::with_capacity(dir.len() + 1 + name.len());
	out.extend_from_slice(dir);
	if !dir.is_empty() {
		out.push(b'/');
	}
	out.extend_from_slice(name);
	out
}

/// Whether folder `dir` is ignored and whether it is a symlink, from its
/// parent's cached listing.
fn entry_facts(cache: &HashMap<RelPath, Listing>, dir: &[u8]) -> (bool, bool) {
	if dir.is_empty() {
		return (false, false);
	}
	let name = dir.rsplit(|&c| c == b'/').next().unwrap_or(dir);
	cache
		.get(parent(dir))
		.and_then(|l| l.find(name, true).map(|i| l.get(i)))
		.map_or_default(|e| (e.flags.has(Flags::IGNORED), e.kind == Kind::SymlinkDir))
}

/// Whether a changed folder holds a `.gitignore` (its rules may have
/// changed).
fn touches_gitignore(listing: Option<&Listing>) -> bool {
	listing.is_some_and(|l| l.find(b".gitignore", false).is_some())
}

/// Folders too broad to index.
fn refuses_index(root: &Path) -> bool {
	root.parent().is_none()
}

#[cfg(test)]
mod tests {
	use std::process::Command;

	use super::*;

	fn state() -> (Main, flume::Receiver<Event>) {
		let (tx, _) = flume::unbounded();
		let (out, rx) = flume::unbounded();
		(Main::new(Config::default(), tx, out, Wake::Noop), rx)
	}

	#[test]
	#[cfg(any(target_os = "macos", target_os = "linux", windows))]
	fn rapid_root_switch_reuses_watch_and_listings() {
		let a = tempfile::tempdir().unwrap();
		let b = tempfile::tempdir().unwrap();
		let a_path = std::fs::canonicalize(a.path()).unwrap();
		let b_path = std::fs::canonicalize(b.path()).unwrap();
		assert!(
			Command::new("git")
				.current_dir(&a_path)
				.args(["init", "-q"])
				.status()
				.unwrap()
				.success()
		);
		let (mut main, events) = state();
		main.open(a_path.clone(), Opts::default());
		let session = main.root.as_ref().unwrap().session;
		assert!(main.root.as_ref().unwrap().watch.is_some());
		let mut listing = Listing::default();
		listing.push(b"kept.txt", Kind::File, Flags::default());
		main.listed(session, Vec::new(), Ok(listing.clone()), Vec::new());
		main
			.root
			.as_mut()
			.unwrap()
			.last_read
			.insert(Vec::new(), Instant::now().checked_sub(POLL * 2).unwrap());
		main.open(b_path.clone(), Opts::default());
		while events.try_recv().is_ok() {}
		main.open(a_path.clone(), Opts::default());
		let root = main.root.as_ref().unwrap();
		assert_eq!(root.session, session, "a warm root must not reopen");
		assert!(root.watch.is_some());
		main.list(Vec::new(), Prio::Visible, true);
		assert!(main.queue.jobs.lock().is_empty(), "cached replay must not list on disk");
		assert!(
			events
				.try_iter()
				.any(|e| matches!(e, Event::Listed { listing: l, .. } if l == listing))
		);

		main.open(b_path, Opts::default());
		while events.try_recv().is_ok() {}
		main.handle(Msg::Watch { session, events: vec![watch::Event::Dir(a_path.clone())] });
		main.timers();
		assert!(main.queue.jobs.lock().is_empty(), "inactive roots must not list");
		assert!(
			matches!(events.try_recv(), Err(flume::TryRecvError::Empty)),
			"inactive roots must not publish data"
		);
		main.open(a_path, Opts::default());
		let root = main.root.as_ref().unwrap();
		assert_eq!(root.session, session);
		assert!(root.due.contains_key(&Vec::new()), "hidden changes must survive reactivation");
		main.stop();
	}

	#[test]
	fn checkout_creation_while_inactive_is_detected_on_return() {
		let a = tempfile::tempdir().unwrap();
		let b = tempfile::tempdir().unwrap();
		let a_path = std::fs::canonicalize(a.path()).unwrap();
		let (mut main, _) = state();
		main.open(a_path.clone(), Opts::default());
		let session = main.root.as_ref().unwrap().session;
		assert!(main.root.as_ref().unwrap().repo.is_none());
		main.open(b.path().to_path_buf(), Opts::default());
		assert!(
			Command::new("git")
				.current_dir(&a_path)
				.args(["init", "-q"])
				.status()
				.unwrap()
				.success()
		);
		main.handle(Msg::Watch { session, events: vec![watch::Event::Dir(a_path.clone())] });
		main.open(a_path, Opts::default());
		let root = main.root.as_ref().unwrap();
		assert_ne!(root.session, session, "a new checkout must reject old in-flight results");
		assert!(root.repo.is_some());
		main.stop();
	}

	#[test]
	fn warm_roots_expire_are_bounded_and_close_releases_them() {
		let dirs: Vec<_> = (0..WARM_ROOTS + 3)
			.map(|_| tempfile::tempdir().unwrap())
			.collect();
		let (mut main, _) = state();
		for dir in &dirs {
			main.open(dir.path().to_path_buf(), Opts::default());
		}
		assert_eq!(main.warm.len(), WARM_ROOTS);
		assert!(!main.warm.iter().any(|r| r.root.path == dirs[0].path()));
		let active = main.root.as_ref().unwrap().session;
		main.evict_warm(Instant::now() + HIDDEN_GRACE);
		assert!(main.warm.is_empty());
		assert_eq!(main.root.as_ref().unwrap().session, active);
		main.open(dirs[0].path().to_path_buf(), Opts::default());
		assert!(main.root.as_ref().unwrap().session > active, "expired roots must open afresh");
		main.request(Request::Close);
		assert!(main.root.is_none());
		assert!(main.warm.is_empty());
		main.stop();
	}

	#[test]
	fn hidden_pane_does_not_relist_pending_changes() {
		let dir = tempfile::tempdir().unwrap();
		let (mut main, _) = state();
		main.open(dir.path().to_path_buf(), Opts::default());
		main
			.root
			.as_mut()
			.unwrap()
			.due
			.insert(Vec::new(), Instant::now());
		main.shown(false);
		main.timers();
		assert!(main.queue.jobs.lock().is_empty());
		assert!(main.root.as_ref().unwrap().due.contains_key(&Vec::new()));
		main.hidden_at = Some(Instant::now().checked_sub(HIDDEN_GRACE).unwrap());
		main.timers();
		assert!(main.root.as_ref().unwrap().watch.is_none());
		main.stop();
	}

	/// Waits up to 5 s for an event `want` accepts.
	fn wait_for(
		w: &Worker,
		woke: &flume::Receiver<()>,
		mut want: impl FnMut(&Event) -> bool,
	) -> Event {
		let end = Instant::now() + Duration::from_secs(5);
		loop {
			while let Some(ev) = w.try_recv() {
				if want(&ev) {
					return ev;
				}
			}
			assert!(Instant::now() < end, "timed out");
			let _ = woke.recv_timeout(Duration::from_millis(50));
		}
	}

	#[test]
	fn identical_relist_still_answers_and_tracks_new_nested_checkouts() {
		let dir = tempfile::tempdir().unwrap();
		let root = dir.path().canonicalize().unwrap();
		let (mut main, events) = state();
		main.open(root.clone(), Opts::default());
		let session = main.root.as_ref().unwrap().session;
		let mut listing = Listing::default();
		listing.push(b"src", Kind::Dir, Flags::default());
		listing.push(b"src2", Kind::Dir, Flags::default());
		main.listed(session, Vec::new(), Ok(listing.clone()), Vec::new());
		while events.try_recv().is_ok() {}
		std::fs::create_dir_all(root.join("src/.git")).unwrap();
		let nested = nested_dirs(&root, b"", &listing);
		main.listed(session, Vec::new(), Ok(listing.clone()), nested);
		assert!(events.is_empty());
		let current = main.root.as_ref().unwrap();
		assert!(current.nested.contains(b"src".as_slice()));

		main.list(Vec::new(), Prio::Visible, true);
		main.listed(session, Vec::new(), Ok(listing.clone()), Vec::new());
		assert!(matches!(events.try_recv(), Ok(Event::Listed { listing: l, .. }) if l == listing));
		assert!(main.root.as_ref().unwrap().nested.is_empty());
		main.stop();
	}

	#[test]
	fn replacing_a_directory_with_a_file_drops_only_its_cached_subtree() {
		for asked in [false, true] {
			let dir = tempfile::tempdir().unwrap();
			let (mut main, events) = state();
			main.open(dir.path().canonicalize().unwrap(), Opts::default());
			let session = main.root.as_ref().unwrap().session;
			let mut old = Listing::default();
			old.push(b"src", Kind::Dir, Flags::default());
			old.push(b"src2", Kind::Dir, Flags::default());
			main.listed(session, Vec::new(), Ok(old), Vec::new());
			for child in ["src", "src2"] {
				let nested = format!("{child}/nested").into_bytes();
				main.listed(session, child.as_bytes().to_vec(), Ok(Listing::default()), vec![nested]);
			}
			while events.try_recv().is_ok() {}
			main.list(Vec::new(), Prio::Visible, asked);
			let mut new = Listing::default();
			new.push(b"src2", Kind::Dir, Flags::default());
			new.push(b"src", Kind::File, Flags::default());
			main.listed(session, Vec::new(), Ok(new.clone()), Vec::new());
			match events.try_recv().unwrap() {
				Event::Listed { listing, .. } if asked => assert_eq!(listing, new),
				Event::Delta { added, removed, .. } if !asked => {
					assert_eq!(removed, [(b"src".to_vec(), true)]);
					assert_eq!(added.get(0).name, b"src");
					assert_eq!(added.get(0).kind, Kind::File);
				},
				_ => panic!("wrong refresh event"),
			}
			let root = main.root.as_ref().unwrap();
			assert!(!root.cache.contains_key(b"src".as_slice()));
			assert!(root.cache.contains_key(b"src2".as_slice()));
			assert!(!root.nested.contains(b"src/nested".as_slice()));
			assert!(root.nested.contains(b"src2/nested".as_slice()));
			main.stop();
		}
	}

	#[test]
	fn nested_checkout_uses_its_own_ignore_rules() {
		let dir = tempfile::tempdir().unwrap();
		let root = std::fs::canonicalize(dir.path()).unwrap();
		let child = root.join("checkout");
		std::fs::create_dir(&child).unwrap();
		assert!(
			Command::new("git")
				.current_dir(&child)
				.args(["init", "-q"])
				.status()
				.unwrap()
				.success()
		);
		std::fs::write(child.join(".gitignore"), "ignored.txt\n").unwrap();
		std::fs::write(child.join("ignored.txt"), "").unwrap();
		let (tx, woke) = flume::unbounded();
		let w = Worker::start(Config::default(), Wake::Channel(tx)).unwrap();
		w.send(Request::Open { root, opts: Opts::default() });
		w.send(Request::List { dir: Vec::new(), prio: Prio::Visible });
		wait_for(&w, &woke, |e| matches!(e, Event::Listed { dir, .. } if dir.is_empty()));
		w.send(Request::List { dir: b"checkout".to_vec(), prio: Prio::Visible });
		let Event::Listed { listing, .. } =
			wait_for(&w, &woke, |e| matches!(e, Event::Listed { dir, .. } if dir == b"checkout"))
		else {
			unreachable!()
		};
		let ignored = listing.get(listing.find(b"ignored.txt", false).unwrap());
		assert!(ignored.flags.has(Flags::IGNORED));
	}

	#[test]
	fn lists_watches_deltas_and_operations() {
		let dir = tempfile::tempdir().unwrap();
		let root = std::fs::canonicalize(dir.path()).unwrap();
		let git = |args: &[&str]| {
			assert!(
				Command::new("git")
					.current_dir(&root)
					.args(args)
					.output()
					.unwrap()
					.status
					.success()
			);
		};
		git(&["init", "-q"]);
		std::fs::create_dir(root.join("src")).unwrap();
		std::fs::write(root.join("src/a.rs"), "a").unwrap();
		std::fs::write(root.join(".gitignore"), "target/\n").unwrap();
		std::fs::create_dir(root.join("target")).unwrap();
		let (tx, woke) = flume::unbounded();
		let config = Config { trash: Trash::Sandbox(root.clone()), ..Config::default() };
		let w = Worker::start(config, Wake::Channel(tx)).unwrap();
		w.send(Request::Open { root: root.clone(), opts: Opts::default() });
		let opened = wait_for(&w, &woke, |e| matches!(e, Event::Opened { .. }));
		assert!(matches!(opened, Event::Opened { error: None, repo: Some(_), .. }));
		w.send(Request::List { dir: Vec::new(), prio: Prio::Visible });
		let Event::Listed { listing, .. } =
			wait_for(&w, &woke, |e| matches!(e, Event::Listed { .. }))
		else {
			unreachable!()
		};
		let target = listing.get(listing.find(b"target", true).unwrap());
		assert!(target.flags.has(Flags::IGNORED));
		// A new file arrives as a delta through the watcher.
		std::fs::write(root.join("new.txt"), "").unwrap();
		let Event::Delta { added, .. } = wait_for(&w, &woke, |e| matches!(e, Event::Delta { .. }))
		else {
			unreachable!()
		};
		assert!(added.find(b"new.txt", false).is_some());
		// An operation, then the folder it touched re-listed.
		w.send(Request::Op {
			id:     9,
			change: Change::Run(ops::Op::Trash { items: vec![root.join("new.txt")] }),
		});
		let Event::OpDone { id, outcome } =
			wait_for(&w, &woke, |e| matches!(e, Event::OpDone { .. }))
		else {
			unreachable!()
		};
		assert_eq!(id, 9);
		assert!(matches!(outcome.record, Some(ops::UndoRecord::Trashed { .. })));
		let Event::Delta { removed, .. } = wait_for(&w, &woke, |e| matches!(e, Event::Delta { .. }))
		else {
			unreachable!()
		};
		assert_eq!(removed, vec![(b"new.txt".to_vec(), false)]);
		// Filter.
		w.send(Request::Filter { generation: 1, query: String::from("ars") });
		let Event::Matches { items, .. } =
			wait_for(&w, &woke, |e| matches!(e, Event::Matches { done: true, generation: 1, .. }))
		else {
			unreachable!()
		};
		assert_eq!(items.first().map(|m| m.path.as_slice()), Some(&b"src/a.rs"[..]));
	}

	#[test]
	fn changes_in_a_quiet_folder_refresh_its_listing() {
		let dir = tempfile::tempdir().unwrap();
		let root = std::fs::canonicalize(dir.path()).unwrap();
		let init = Command::new("git")
			.current_dir(&root)
			.args(["init", "-q"])
			.output()
			.unwrap();
		assert!(init.status.success());
		std::fs::create_dir(root.join("logs")).unwrap();
		// Spelled as given (`/var/…` on macOS, not the root's `/private/var/…`);
		// the root itself and its parent are quiet too, which silences nothing.
		let config = Config {
			quiet: vec![
				dir.path().join("logs"),
				dir.path().to_path_buf(),
				dir.path().parent().unwrap().to_path_buf(),
			],
			..Config::default()
		};
		let (tx, _) = flume::unbounded();
		let (out, _events) = flume::unbounded();
		let mut main = Main::new(config, tx, out, Wake::Noop);
		main.open(root.clone(), Opts::default());
		let session = main.root.as_ref().unwrap().session;
		main.listed(session, b"logs".to_vec(), Ok(Listing::default()), Vec::new());
		let logs = root.join("logs");
		main.handle(Msg::Watch { session, events: vec![watch::Event::Dir(logs)] });
		let quiet = main.root.as_ref().unwrap();
		assert!(quiet.due.contains_key(&b"logs"[..]), "the listed quiet folder was not re-read");
		main.stop();
	}
}
