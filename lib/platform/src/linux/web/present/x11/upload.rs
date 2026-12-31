//! A slow X connection must not block the window thread inside a whole page
//! upload. Keep dirty spans of the latest image, not a queue of stale frames.

use std::ops::Range;

use crate::WebRect;

/// Two batches can overlap a round trip. Leave room for input and the
/// parent window between them, including on servers with BIG-REQUESTS.
pub(super) const BATCH_PIXELS: u32 = 128 * 1024 / 4;

#[derive(Default)]
pub(super) struct Upload {
	/// Visible source rectangle. Rows and their spans are in image pixels.
	pub crop: WebRect,
	rows:     Vec<Range<u32>>,
	pending:  usize,
	next:     usize,
	flight:   u8,
}

impl Upload {
	/// A move, exposure or new crop invalidates the child's contents, but
	/// requests already sent to that same child still count until delivered.
	pub fn place(&mut self, crop: WebRect, force: bool) {
		if force || self.crop != crop {
			// Repeated exposures of the same page must not starve its lower rows.
			if self.crop != crop {
				self.next = 0;
				self.crop = crop;
			}
			self.rows.clear();
			self
				.rows
				.resize(crop.height as usize, crop.x..crop.x + crop.width);
			self.pending = self.rows.len();
		}
	}

	fn mark(&mut self, index: usize, span: Range<u32>) {
		let row = &mut self.rows[index];
		if row.start == row.end {
			self.pending += 1;
			*row = span;
		} else {
			row.start = row.start.min(span.start);
			row.end = row.end.max(span.end);
		}
	}

	/// Clip a patch to what the child displays. An uncovered area will be
	/// repainted from the retained image, including patches outside this crop.
	pub fn patch(&mut self, rect: WebRect) {
		let crop = self.crop;
		let x = rect.x.max(crop.x)..(rect.x + rect.width).min(crop.x + crop.width);
		if x.is_empty() {
			return;
		}
		for y in rect.y.max(crop.y)..(rect.y + rect.height).min(crop.y + crop.height) {
			self.mark((y - crop.y) as usize, x.clone());
		}
	}

	/// Whole frames can also differ by just a caret. The two image slots
	/// hold consecutive frames; unsent differences stay marked across frames.
	pub fn compare(&mut self, width: u32, old: &[u8], new: &[u8]) {
		let crop = self.crop;
		for y in 0..crop.height {
			let start = ((crop.y + y) as usize * width as usize + crop.x as usize) * 4;
			let range = start..start + crop.width as usize * 4;
			let (a, b) = (&old[range.clone()], &new[range]);
			if a == b {
				continue;
			}
			let pixels = a.as_chunks::<4>().0.iter().zip(b.as_chunks::<4>().0);
			let left = pixels
				.clone()
				.position(|(a, b)| a != b)
				.expect("changed pixel");
			let right = pixels
				.rev()
				.position(|(a, b)| a != b)
				.expect("changed pixel");
			self.mark(y as usize, crop.x + left as u32..crop.x + crop.width - right as u32);
		}
	}

	pub const fn ready(&self) -> bool {
		self.pending != 0 && self.flight < 2
	}

	pub fn sent(&mut self) {
		self.flight += 1;
	}

	pub fn delivered(&mut self) {
		self.flight = self.flight.saturating_sub(1);
	}

	/// One request-sized rectangle. Rotate through the rows so activity at
	/// the top of the page cannot starve the rest of a large repaint.
	pub fn take(&mut self, pixels: u32) -> Option<WebRect> {
		if !self.ready() || pixels == 0 {
			return None;
		}
		while self.rows[self.next].is_empty() {
			self.next = (self.next + 1) % self.rows.len();
		}
		let index = self.next;
		let row = self.rows[index].clone();
		let width = (row.end - row.start).min(pixels);
		let mut height = 1;
		if width < row.end - row.start {
			self.rows[index].start += width;
		} else {
			let max_rows = (pixels / width) as usize;
			while height < max_rows && self.rows.get(index + height) == Some(&row) {
				height += 1;
			}
			self.rows[index..index + height].fill(0..0);
			self.pending -= height;
			self.next = (index + height) % self.rows.len();
		}
		Some(WebRect { x: row.start, y: self.crop.y + index as u32, width, height: height as u32 })
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	fn rect(x: u32, y: u32, width: u32, height: u32) -> WebRect {
		WebRect { x, y, width, height }
	}

	#[test]
	fn sparse_changes_are_clipped_and_unsent_pixels_survive_later_frames() {
		let mut upload = Upload::default();
		let crop = rect(2, 1, 6, 4);
		upload.place(crop, false);
		assert_eq!(upload.take(24), Some(crop));
		let old = [0; 10 * 5 * 4];
		let mut new = old;
		new[0] = 1;
		new[(10 + 3) * 4 + 2] = 1;
		upload.compare(10, &old, &new);
		upload.compare(10, &new, &new);
		upload.patch(rect(0, 3, 4, 4));
		upload.patch(rect(3, 3, 2, 2));
		upload.patch(rect(8, 1, 2, 3));
		assert_eq!(upload.take(100), Some(rect(3, 1, 1, 1)));
		assert_eq!(upload.take(100), Some(rect(2, 3, 3, 2)));
		assert!(!upload.ready());
	}

	#[test]
	fn repeated_exposure_still_reaches_the_bottom_of_a_large_page() {
		let mut upload = Upload::default();
		let crop = rect(5, 10, 1024, 768);
		for y in (10..778).step_by(32) {
			upload.place(crop, true);
			assert_eq!(upload.take(BATCH_PIXELS), Some(rect(5, y, 1024, 32)));
		}
	}

	#[test]
	fn congestion_defers_the_latest_crop_and_exposure_repaints_it() {
		let mut upload = Upload::default();
		upload.place(rect(0, 0, 100, 50), false);
		for y in [0, 10] {
			assert_eq!(upload.take(1000), Some(rect(0, y, 100, 10)));
			upload.sent();
			upload.patch(rect(0, 0, 100, 1));
		}
		assert!(!upload.ready());
		upload.place(WebRect::default(), false);
		let crop = rect(20, 1, 8, 1);
		upload.place(crop, false);
		assert_eq!(upload.take(5), None);
		upload.delivered();
		assert_eq!(upload.take(5), Some(rect(20, 1, 5, 1)));
		assert_eq!(upload.take(5), Some(rect(25, 1, 3, 1)));
		upload.place(crop, false);
		assert!(!upload.ready());
		upload.place(crop, true);
		assert_eq!(upload.take(1000), Some(crop));
	}
}
