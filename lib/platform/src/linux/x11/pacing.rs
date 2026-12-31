use std::cell::Cell;

/// Spaces dirty frames rather than running a refresh loop. Both classes share
/// the same last start: an earlier typing frame replaces the next bulk frame.
pub(super) struct Pacing {
	last_start:    Cell<f64>,
	work:          Cell<f64>,
	typing_until:  Cell<f64>,
	typing_frames: Cell<u8>,
}

impl Pacing {
	pub(super) fn new() -> Self {
		Self {
			last_start: Cell::new(f64::NEG_INFINITY),
			work: Cell::new(0.0),
			typing_until: Cell::new(f64::NEG_INFINITY),
			typing_frames: Cell::new(0),
		}
	}

	pub(super) fn typed(&self, now: f64) {
		// Reserve one frame for local feedback and one for a later PTY echo.
		// Keys coalesced into the same frame don't accumulate credit for a
		// subsequent flood of output.
		self.typing_frames.set(2);
		self.typing_until.set(now + 0.100);
	}

	pub(super) fn due(&self, now: f64, minimum_period: f64) -> f64 {
		let work = self.work.get();
		let last = self.last_start.get();
		// Synchronous work has already finished. A historical cost estimate
		// should throttle bulk output, not delay a key after a cheap frame.
		let typing = last + minimum_period;
		if self.typing_frames.get() > 0 && now.max(typing) < self.typing_until.get() {
			return typing;
		}
		last + minimum_period.max(1.0 / 60.0).max(work * 1.25)
	}

	pub(super) fn finished(&self, start: f64, elapsed: f64) {
		self.last_start.set(start);
		self
			.typing_frames
			.set(self.typing_frames.get().saturating_sub(1));
		// Back off promptly when a frame is expensive; recover gradually,
		// without letting a long stall penalize future frames indefinitely.
		let sample = elapsed.min(0.050);
		self.work.set(sample.max((self.work.get() + sample) * 0.5));
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn typing_can_advance_a_bulk_frame_but_not_exceed_the_configured_cap() {
		let pace = Pacing::new();
		pace.finished(1.0, 0.004);
		let frame120 = 1.0 / 120.0;
		let frame60 = 1.0 / 60.0;
		assert_eq!(pace.due(1.005, frame120), 1.0 + frame60);
		pace.typed(1.005);
		assert_eq!(pace.due(1.005, frame120), 1.0 + frame120);
		assert_eq!(pace.due(1.005, frame60), 1.0 + frame60);

		pace.finished(1.100, 0.004);
		assert_eq!(pace.due(1.101, frame120), 1.100 + frame60);
	}

	#[test]
	fn stale_upload_cost_does_not_delay_typing_or_echo() {
		let pace = Pacing::new();
		let cap = 1.0 / 120.0;
		pace.finished(1.0, 0.050);
		pace.finished(1.100, 0.002);
		pace.typed(1.103);
		pace.typed(1.104);
		let key = 1.100 + cap;
		assert_eq!(pace.due(1.104, cap), key);
		pace.finished(key, 0.002);
		let echo = key + cap;
		assert_eq!(pace.due(key + 0.003, cap), echo);
		pace.finished(echo, 0.002);
		// A burst following the echo is bulk again, even within 100 ms.
		assert!(pace.due(echo + 0.003, cap) >= echo + 1.0 / 60.0);
		pace.typed(echo + 0.004);
		assert_eq!(pace.due(echo + 0.004, cap), echo + cap);
	}

	#[test]
	fn costly_bulk_frames_back_off_then_recover_without_replaying_frames() {
		let pace = Pacing::new();
		let frame60 = 1.0 / 60.0;
		pace.finished(1.0, 0.040);
		assert_eq!(pace.due(1.040, frame60), 1.050);
		assert!(pace.due(2.0, frame60) < 2.0);
		pace.finished(2.0, 0.005);
		pace.finished(2.1, 0.005);
		assert!(pace.due(2.11, frame60) < 2.1 + 0.020);
		pace.finished(2.2, 0.005);
		assert_eq!(pace.due(2.21, frame60), 2.2 + frame60);
	}
}
