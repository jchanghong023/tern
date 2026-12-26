//! Applies the workspace-edit data format without language server integration.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use stencil_lsp::{position::text_edits_to_changeset, types::TextEdit, uri::uri_to_path};
use stencil_textbuf::Rope;
use stencil_thread::Qos;

use super::{disk, hub::Sink, wire::Reply};

/// Applies text edits to a closed file on disk atomically.
fn apply_edits_to_disk(path: &Path, edits: &[TextEdit]) -> Result<(), String> {
	let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
	let text =
		String::from_utf8(bytes).map_err(|e| format!("{}: invalid UTF-8: {e}", path.display()))?;
	let mut rope = Rope::from(text.as_str());
	let cs = text_edits_to_changeset(&rope, edits);
	cs.apply(&mut rope);
	let meta = stencil_textbuf::encoding::Meta::default();
	disk::save(path, stencil_textbuf::encoding::encode(&rope, &meta))
		.map_err(|e| format!("{}: {e}", path.display()))?;
	Ok(())
}

/// Resolves a `file://` URI into a canonical path if it exists on disk, else the decoded path.
pub(super) fn resolve_uri_path(uri: &str) -> Result<PathBuf, String> {
	let path = uri_to_path(uri).map_err(|e| e.to_string())?;
	Ok(dunce::canonicalize(&path).unwrap_or(path))
}

/// Applies edits for closed files off the hub thread and reports the result.
pub(super) fn apply_closed_edits_async(
	id: u64,
	open_applied: usize,
	closed: Vec<(PathBuf, Vec<TextEdit>)>,
	sink: Sink,
) {
	if closed.is_empty() {
		sink.send(Reply::LspResponse {
			id,
			ok: true,
			payload_json: json!({ "files": open_applied }).to_string(),
		});
		return;
	}
	let reply = sink.clone();
	let worker = stencil_thread::Builder::new("tern-workspace-edit", Qos::User).spawn(move || {
		let mut count = open_applied;
		for (path, edits) in closed {
			if let Err(err) = apply_edits_to_disk(&path, &edits) {
				reply.send(Reply::LspResponse {
					id,
					ok: false,
					payload_json: Value::String(err).to_string(),
				});
				return;
			}
			count += 1;
		}
		reply.send(Reply::LspResponse {
			id,
			ok: true,
			payload_json: json!({ "files": count }).to_string(),
		});
	});
	if let Err(err) = worker {
		sink.send(Reply::LspResponse {
			id,
			ok: false,
			payload_json: Value::String(err.to_string()).to_string(),
		});
	}
}
