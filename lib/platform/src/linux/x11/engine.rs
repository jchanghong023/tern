//! XIM carries compositions, not the selected engine. Sample IBus's private
//! bus only while the indicator is visible and focused. The CentOS 7 IBus
//! signal stream disconnects on an engine change; GlobalEngine also works
//! there. No per-key queries or process launches on the input path.

use std::{
	process::Command,
	sync::Arc,
	time::{Duration, Instant},
};

use parking_lot::Mutex;
use stencil_thread::Qos;
use tokio::{
	task::JoinHandle,
	time::{sleep, timeout},
};
use zbus::{Connection, Variant, connection::Builder};

use crate::linux::{shared::Message, window::Win};

const LIMIT: Duration = Duration::from_secs(if super::CENTOS7_CORE { 4 } else { 2 });
const IBUS: &str = "org.freedesktop.IBus";
const PATH: &str = "/org/freedesktop/IBus";

pub(super) struct Observer {
	name: Arc<Mutex<Option<Arc<str>>>>,
	task: JoinHandle<()>,
}

impl Drop for Observer {
	fn drop(&mut self) {
		self.task.abort();
	}
}

impl Observer {
	pub(super) fn start(win: &Win) -> Self {
		let name = Arc::new(Mutex::new(None));
		let current = Arc::clone(&name);
		let waker = Arc::clone(&win.shared.waker);
		let id = win.id;
		let task = stencil_os::io(Qos::Utility).spawn(async move {
			let publish = |next: Option<&str>| {
				let next =
					next.filter(|s| !s.is_empty() && s.len() <= 128 && !s.contains(char::is_control));
				let mut last = current.lock();
				if last.as_deref() != next {
					*last = next.map(Arc::from);
					waker.send(Message::Wake(id));
				}
			};
			loop {
				if let Ok(Some(conn)) = timeout(LIMIT, connect()).await {
					while let Some(reply) = selected(&conn).await {
						let body = reply.body();
						let value = body.deserialize::<Variant<'_>>().ok();
						publish(value.as_ref().and_then(identifier));
						sleep(Duration::from_millis(350)).await;
					}
				}
				// IBus creates a new private address on restart.
				publish(None);
				sleep(Duration::from_secs(3)).await;
			}
		});
		Self { name, task }
	}

	pub(super) fn name(&self) -> Option<Arc<str>> {
		self.name.lock().clone()
	}
}

async fn connect() -> Option<Connection> {
	let address = stencil_os::unblock(Qos::Utility, ibus_address)
		.await
		.ok()??;
	Builder::address(address.as_str())
		.method_timeout(LIMIT)
		.build()
		.await
		.ok()
}

async fn selected(conn: &Connection) -> Option<zbus::Message> {
	conn
		.call_method(
			Some(IBUS),
			PATH,
			Some("org.freedesktop.DBus.Properties"),
			"Get",
			&(IBUS, "GlobalEngine"),
		)
		.await
		.ok()
}

fn identifier<'a>(mut value: &'a Variant<'_>) -> Option<&'a str> {
	// Get wraps the property's variant; IBus itself declares GlobalEngine
	// as a variant containing the serialized descriptor.
	while let Variant::Variant(inner) = value {
		value = inner;
	}
	let Variant::Structure(desc) = value else {
		return None;
	};
	// IBusEngineDesc: type name, attachments, engine name, ...
	let [Variant::Str(kind), _, Variant::Str(name), ..] = desc.fields() else {
		return None;
	};
	(kind.as_str() == "IBusEngineDesc").then_some(name.as_str())
}

fn ibus_address() -> Option<String> {
	if let Ok(address) = std::env::var("IBUS_ADDRESS") {
		return Some(address);
	}
	let mut command = Command::new("ibus");
	command.arg("address");
	let bytes = stencil_os::bounded::output(command, None, Instant::now() + LIMIT, 4096).ok()?;
	let address = std::str::from_utf8(&bytes).ok()?.trim();
	address.starts_with("unix:").then(|| address.to_owned())
}
