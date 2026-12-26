//! Surfaces, swapchains and drawables.
//!
//! An image is acquired with a semaphore from the swapchain's pool, which
//! the frame's submission waits on; the submission signals the image's own
//! present semaphore, which the present waits on (one per image, so an
//! image acquired again finds its last present done with it). An image
//! acquired and never presented (a drawable dropped, or one acquired as
//! the swapchain went out of date) is handed out again by the next acquire
//! with its semaphore still pending. A swapchain destroys only semaphores
//! with nothing pending: one replaced or dropped hands the pending ones to
//! its lane ([`Core::consume`]), which submits a wait on them and destroys
//! them once it ran, unless the device is lost: then they are leaked, never
//! waited on.
//!
//! Android composites a swapchain whose transform differs from the
//! display's in an extra pass, and reports it suboptimal every frame. The
//! contract's drawables are in the window's orientation, so the swapchain
//! keeps the identity transform and such reports are expected, not
//! outdated (see the report's pre-rotation contract request).

use std::sync::{
	Arc,
	atomic::{AtomicBool, Ordering},
};
#[cfg(target_os = "linux")]
use std::time::{Duration, Instant};

use ash::vk;
use parking_lot::Mutex;
use smallvec::SmallVec;

use super::{Vulkan, conv, device::Core, instance::LOADER_RECORDS, resources::Texture};
use crate::gpu::{Acquired, Error, Pacing, SurfaceCaps, SurfaceConfig, SurfaceTarget, backend};

/// How long an acquire waits for an image at most: about a refresh, so a
/// window whose images the compositor holds back drops a frame instead of
/// stalling the thread every window draws on.
///
/// Android's buffer queue paces its one window by that wait: a dequeue
/// waits for the compositor to release an image, a refresh or more while
/// the GPU runs behind and far longer while an adaptive panel idles below
/// 60 Hz. A refresh's timeout there would drop those frames and, three in a
/// row, replace a swapchain that is only busy: it waits up to a second.
const ACQUIRE_TIMEOUT_NS: u64 = if cfg!(target_os = "android") {
	1_000_000_000
} else {
	16_000_000
};

/// Acquires in a row that time out before the swapchain is replaced: a
/// compositor that never releases its images (NVIDIA under `KWin`'s explicit
/// sync) would otherwise starve the window for good.
const TIMEOUTS_BEFORE_REPLACING: u8 = 3;

/// A timeout is not a loss signal while the software presenter holds images
/// for X11 uploads. Vulkan does not expose byte progress, so leave generous
/// room for transport and queued work before trying a speculative recovery.
#[cfg(target_os = "linux")]
#[derive(Debug)]
struct UploadWatchdog {
	budget:  Duration,
	/// First and last timeouts in the current run of retries.
	retries: Option<(Instant, Instant)>,
}

#[cfg(target_os = "linux")]
impl UploadWatchdog {
	fn new(size: [u32; 2]) -> Self {
		let bytes = u64::from(size[0]) * u64::from(size[1]) * 4;
		// Allow a full 32-bit upload at 128 KiB/s plus queue/round-trip slack.
		let budget = Duration::from_secs(30 + bytes.div_ceil(128 * 1024));
		Self { budget, retries: None }
	}

	fn timed_out(&mut self, now: Instant) -> bool {
		// Idle or hidden time is not evidence of an acquisition stall.
		let since = self
			.retries
			.filter(|&(_, last)| now - last < Duration::from_secs(1))
			.map_or(now, |(since, _)| since);
		self.retries = Some((since, now));
		now - since >= self.budget
	}
}

/// A `VkSurfaceKHR`, destroyed after every swapchain of it.
pub struct SurfaceHandle {
	core:                Arc<Core>,
	raw:                 vk::SurfaceKHR,
	incremental_present: bool,
	/// Retained through `destroy_surface`, including when in-flight images
	/// keep a retired swapchain alive past the window's close.
	#[cfg(target_os = "linux")]
	commits:             Option<Arc<stencil_thread::CommitGate>>,
	/// A software X11 upload can hold an image across many refreshes.
	#[cfg(target_os = "linux")]
	wire_paced:          bool,
}

impl std::fmt::Debug for SurfaceHandle {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_struct("SurfaceHandle")
			.field("raw", &self.raw)
			.finish_non_exhaustive()
	}
}

impl Drop for SurfaceHandle {
	fn drop(&mut self) {
		if let Some(loader) = &self.core.instance.surface {
			// SAFETY: every swapchain of the surface held it and is gone.
			unsafe { loader.destroy_surface(self.raw, None) };
		}
	}
}

impl SurfaceHandle {
	/// The surface's current transform.
	fn transform(&self) -> Option<vk::SurfaceTransformFlagsKHR> {
		let loader = self.core.instance.surface.as_ref()?;
		// SAFETY: the surface and physical device are live.
		unsafe { loader.get_physical_device_surface_capabilities(self.core.physical, self.raw) }
			.ok()
			.map(|capabilities| capabilities.current_transform)
	}
}

/// A `VkSwapchainKHR`, destroyed after its images' views.
pub struct SwapHandle {
	core:    Arc<Core>,
	raw:     vk::SwapchainKHR,
	surface: Arc<SurfaceHandle>,
}

impl std::fmt::Debug for SwapHandle {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_struct("SwapHandle")
			.field("raw", &self.raw)
			.finish_non_exhaustive()
	}
}

impl Drop for SwapHandle {
	fn drop(&mut self) {
		if let Some(loader) = &self.core.swapchain {
			// SAFETY: every image view and submission of it is gone. The
			// owning Swapchain already waited out presents before destroying
			// their semaphores, or setup failed before any present was possible.
			// Waiting again here would drain unrelated work on the same queue.
			unsafe { loader.destroy_swapchain(self.raw, None) };
		}
	}
}

/// What acquiring and presenting share of a swapchain.
#[derive(Debug, Default)]
struct SwapState {
	/// Acquire semaphores with nothing pending, free for the next acquire.
	/// Every other one is in `held`, a [`Drawable`] or a submission.
	free:             Vec<vk::Semaphore>,
	/// Images acquired and not presented, with their pending semaphores.
	held:             Vec<(u32, vk::Semaphore)>,
	/// The swapchain no longer matches its window.
	outdated:         bool,
	/// The system took the surface away.
	lost:             bool,
	/// This swapchain has a successful present to use as the damage base.
	presented:        bool,
	/// The display's transform differs from the swapchain's: suboptimal
	/// reports are expected.
	rotated:          bool,
	/// The driver called the swapchain suboptimal: it is replaced at the
	/// next acquire, once the image at hand is shown.
	suboptimal:       bool,
	/// It replaced a swapchain the driver called suboptimal: when it is
	/// called so too, it stays.
	after_suboptimal: bool,
	/// Acquires in a row that got no image in time.
	timeouts:         u8,
	#[cfg(target_os = "linux")]
	upload_watchdog:  Option<UploadWatchdog>,
}

impl SwapState {
	fn acquired(&mut self) {
		self.timeouts = 0;
		#[cfg(target_os = "linux")]
		if let Some(watchdog) = &mut self.upload_watchdog {
			watchdog.retries = None;
		}
	}

	/// The driver called the swapchain suboptimal (an acquire or a present
	/// did, the window's transform aside). The image it gave still shows:
	/// Vulkan counts a suboptimal acquire a success, and some window
	/// systems call every swapchain suboptimal (Mesa's Wayland swapchains
	/// while the compositor's preferred buffer modifiers are out of reach,
	/// Xwayland's while it copies), where waiting for an optimal one would
	/// show nothing. One replacement is tried; a replacement called
	/// suboptimal in turn is kept.
	const fn suboptimal(&mut self) {
		if !self.after_suboptimal {
			self.suboptimal = true;
			self.outdated = true;
		}
	}
}

/// A configured swapchain: its images and semaphores.
pub struct Swapchain {
	core:       Arc<Core>,
	handle:     Arc<SwapHandle>,
	images:     Vec<Texture>,
	/// Per image: the semaphore its present waits on.
	present:    Vec<vk::Semaphore>,
	/// Per image: no pass used it yet, so it is in `UNDEFINED`.
	fresh:      Vec<AtomicBool>,
	/// The transform the swapchain was made with.
	transform:  vk::SurfaceTransformFlagsKHR,
	/// A Wayland swapchain belongs to exactly one mapping of its window.
	#[cfg(target_os = "linux")]
	generation: u64,
	state:      Mutex<SwapState>,
}

impl std::fmt::Debug for Swapchain {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_struct("Swapchain")
			.field("images", &self.images.len())
			.finish_non_exhaustive()
	}
}

impl Drop for Swapchain {
	fn drop(&mut self) {
		self.core.queue_idle();
		let state = self.state.get_mut();
		// A drawable that outlived its surface gave its semaphore back after
		// the swapchain was retired.
		self
			.core
			.orphan(state.held.drain(..).map(|(_, semaphore)| semaphore));
		// SAFETY: a free semaphore has nothing pending; every submission that
		// signaled a present semaphore ran (each held the swapchain), and the
		// queue is idle.
		unsafe {
			for &semaphore in state.free.iter().chain(&self.present) {
				self.core.raw.destroy_semaphore(semaphore, None);
			}
		}
	}
}

impl Swapchain {
	/// Marks the swapchain outdated so the next acquire replaces it.
	pub fn invalidate(&self) {
		self.state.lock().outdated = true;
	}

	/// Takes back an acquire semaphore whose wait ran.
	pub fn release(&self, semaphore: vk::Semaphore) {
		self.state.lock().free.push(semaphore);
	}

	/// Whether no submission the queue accepted used image `index` yet: it
	/// is still in `UNDEFINED`.
	pub fn fresh(&self, index: u32) -> bool {
		self
			.fresh
			.get(index as usize)
			.is_some_and(|fresh| fresh.load(Ordering::Acquire))
	}

	/// Notes that the queue accepted a submission that leaves image `index`
	/// presentable.
	pub fn used(&self, index: u32) {
		if let Some(fresh) = self.fresh.get(index as usize) {
			fresh.store(false, Ordering::Release);
		}
	}

	/// The semaphore image `index`'s present waits on.
	pub fn present_semaphore(&self, index: u32) -> vk::Semaphore {
		self.present[index as usize]
	}

	/// Whether a suboptimal report only means the display turned: the
	/// swapchain is as large as before, rotated by the compositor.
	fn turned(&self, state: &mut SwapState) -> bool {
		if !state.rotated {
			state.rotated = self
				.handle
				.surface
				.transform()
				.is_some_and(|current| current != self.transform);
		}
		state.rotated
	}

	/// Presents image `index` on `queue` (held by the caller).
	pub fn present(&self, core: &Core, queue: vk::Queue, index: u32, damage: Option<&[[u32; 4]]>) {
		let Some(loader) = &core.swapchain else {
			return;
		};
		let waits = [self.present[index as usize]];
		let swapchains = [self.handle.raw];
		let indices = [index];
		let mut info = vk::PresentInfoKHR::default()
			.wait_semaphores(&waits)
			.swapchains(&swapchains)
			.image_indices(&indices);
		let rects = damage
			.filter(|_| {
				let state = self.state.lock();
				state.presented && !state.outdated && !state.lost && !state.rotated
			})
			.map(|damage| {
				damage
					.iter()
					.map(|&[x, y, width, height]| {
						vk::RectLayerKHR::default()
							.offset(vk::Offset2D { x: x as i32, y: y as i32 })
							.extent(vk::Extent2D { width, height })
							.layer(0)
					})
					.collect::<SmallVec<[vk::RectLayerKHR; crate::damage::MAX_RECTS]>>()
			});
		let regions;
		let mut incremental;
		if let Some(rects) = &rects {
			regions = [vk::PresentRegionKHR::default().rectangles(rects)];
			incremental = vk::PresentRegionsKHR::default().regions(&regions);
			info = info.push_next(&mut incremental);
		}
		let present = || {
			#[cfg(target_os = "linux")]
			let _presenting = crate::gpu::presenting();
			// SAFETY: the image was acquired and its present semaphore is
			// signaled by the submission just made; the queue is the caller's.
			// On Wayland the gate owns the surface through the entire call.
			unsafe { loader.queue_present(queue, &info) }
		};
		#[cfg(target_os = "linux")]
		let presented = if let Some(commits) = &self.handle.surface.commits {
			let Some(result) = commits.present_buffer(self.generation, present) else {
				// Unmapped since acquire. Submission already signals this
				// image's semaphore: retire the swapchain, never re-signal it.
				// As on an out-of-date present the flight pins it until done.
				self.state.lock().outdated = true;
				return;
			};
			result
		} else {
			present()
		};
		#[cfg(not(target_os = "linux"))]
		let presented = present();
		let mut state = self.state.lock();
		if self.handle.surface.incremental_present {
			state.presented = presented.is_ok();
		}
		match presented {
			Ok(false) => {},
			Ok(true) => {
				if !self.turned(&mut state) {
					state.suboptimal();
				}
			},
			Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => state.outdated = true,
			Err(vk::Result::ERROR_SURFACE_LOST_KHR) => state.lost = true,
			Err(e) => {
				drop(state);
				core.faults.raise(core.error("presenting", e));
			},
		}
	}

	/// The pending semaphores of images acquired and never presented, for
	/// [`Core::consume`] to wait on.
	pub fn take_held(&self) -> Vec<vk::Semaphore> {
		self
			.state
			.lock()
			.held
			.drain(..)
			.map(|(_, semaphore)| semaphore)
			.collect()
	}
}

/// What a submission takes of a drawable to present it.
pub struct Presented {
	/// The swapchain.
	pub swapchain: Arc<Swapchain>,
	/// The image's index.
	pub index:     u32,
	/// The semaphore its acquire signals.
	pub acquire:   vk::Semaphore,
	/// The image.
	pub texture:   Texture,
	/// Pixels changed since the preceding successful present.
	pub damage:    Option<Vec<[u32; 4]>>,
}

/// One frame of a surface.
pub struct Drawable {
	texture: Texture,
	/// The swapchain, image index and acquire semaphore; taken by the
	/// submission that presents it.
	image:   Option<(Arc<Swapchain>, u32, vk::Semaphore)>,
	damage:  Option<Vec<[u32; 4]>>,
}

impl std::fmt::Debug for Drawable {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_struct("Drawable")
			.field("texture", &self.texture)
			.finish_non_exhaustive()
	}
}

impl Drop for Drawable {
	fn drop(&mut self) {
		// Unpresented, the image goes back to its swapchain for the next
		// acquire, its semaphore still pending.
		if let Some((swapchain, index, semaphore)) = self.image.take() {
			let mut state = swapchain.state.lock();
			if swapchain.handle.surface.incremental_present {
				// The renderer can have advanced its baseline even when
				// recording or queue submission drops this drawable.
				state.presented = false;
			}
			state.held.push((index, semaphore));
		}
	}
}

impl Drawable {
	/// The swapchain, image index and acquire semaphore, while the drawable
	/// still owns them (a drop gives them back to the swapchain).
	pub fn image(&self) -> Option<(&Arc<Swapchain>, u32, vk::Semaphore)> {
		self
			.image
			.as_ref()
			.map(|(swapchain, index, acquire)| (swapchain, *index, *acquire))
	}

	/// The swapchain image.
	pub fn raw_image(&self) -> vk::Image {
		self.texture.0.image
	}

	/// The parts a submission presents, which the drawable no longer gives
	/// back as it drops: taken only once the queue accepted the submission
	/// that waits on its acquire semaphore.
	pub fn into_parts(mut self) -> Option<Presented> {
		let (swapchain, index, acquire) = self.image.take()?;
		Some(Presented {
			swapchain,
			index,
			acquire,
			texture: self.texture.clone(),
			damage: self.damage.take(),
		})
	}
}

impl backend::Drawable<Vulkan> for Drawable {
	fn texture(&self) -> Texture {
		self.texture.clone()
	}

	fn set_damage(&mut self, damage: Option<Vec<[u32; 4]>>) {
		let Some((swapchain, ..)) = &self.image else {
			return;
		};
		if swapchain.handle.surface.incremental_present
			&& swapchain.transform == vk::SurfaceTransformFlagsKHR::IDENTITY
		{
			let [w, h] = self.texture.0.size;
			// Renderer regions are already in device pixels. If a region
			// falls outside this image, omit the hint rather than truncate it.
			self.damage = damage.filter(|rects| {
				!rects.is_empty()
					&& rects.iter().all(|&[x, y, rw, rh]| {
						rw > 0 && rh > 0 && rw <= w && rh <= h && x <= w - rw && y <= h - rh
					})
			});
		}
	}
}

/// A window's presentation target.
pub struct Surface {
	core:      Arc<Core>,
	handle:    Arc<SurfaceHandle>,
	swapchain: Option<Arc<Swapchain>>,
	/// Configured while the window had no area (a minimized Win32 window's
	/// surface extent is 0 by 0): no swapchain can exist until it has one.
	hidden:    bool,
}

impl std::fmt::Debug for Surface {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_struct("Surface")
			.field("handle", &self.handle)
			.finish_non_exhaustive()
	}
}

impl Drop for Surface {
	fn drop(&mut self) {
		if let Some(swapchain) = self.swapchain.take() {
			self.core.consume(&swapchain);
		}
	}
}

/// A surface presenting to `target`.
///
/// # Safety
/// `target` names a live native object that outlives the surface.
pub unsafe fn surface(core: &Arc<Core>, target: SurfaceTarget) -> Result<Surface, Error> {
	let instance = &core.instance;
	let unsupported = || {
		Error::CreateSurface(
			stencil_i18n::tr!("error.the_vulkan_driver_has_no_surface_for_it").into_owned(),
		)
	};
	#[cfg(target_os = "linux")]
	let mut commits = None;
	#[cfg(target_os = "linux")]
	let incremental_present =
		core.incremental_present && matches!(&target, SurfaceTarget::Xcb { .. });
	#[cfg(not(target_os = "linux"))]
	let incremental_present = false;
	// Incremental present is enabled only for the compatibility build's CPU
	// Vulkan driver; the X11 host supplies the mode and server capability.
	#[cfg(target_os = "linux")]
	let wire_paced =
		incremental_present && matches!(&target, SurfaceTarget::Xcb { wire_paced: true, .. });
	let raw = match target {
		#[cfg(target_os = "linux")]
		SurfaceTarget::Wayland { display, surface, commits: gate } => {
			commits = Some(gate);
			let loader = instance.wayland.as_ref().ok_or_else(unsupported)?;
			let info = vk::WaylandSurfaceCreateInfoKHR::default()
				.display(display.as_ptr())
				.surface(surface.as_ptr());
			// SAFETY: the caller keeps the display and surface alive.
			unsafe { loader.create_wayland_surface(&info, None) }
		},
		#[cfg(target_os = "linux")]
		SurfaceTarget::Xcb { connection, window, .. } => {
			let loader = instance.xcb.as_ref().ok_or_else(unsupported)?;
			let info = vk::XcbSurfaceCreateInfoKHR::default()
				.connection(connection.as_ptr())
				.window(window.get());
			// SAFETY: the caller keeps the connection and window alive.
			unsafe { loader.create_xcb_surface(&info, None) }
		},
		#[cfg(target_os = "android")]
		SurfaceTarget::Window(window) => {
			let loader = instance.android.as_ref().ok_or_else(unsupported)?;
			let info = vk::AndroidSurfaceCreateInfoKHR::default().window(window.as_ptr());
			// SAFETY: the caller keeps the window alive.
			unsafe { loader.create_android_surface(&info, None) }
		},
		#[cfg(windows)]
		SurfaceTarget::Hwnd(hwnd) => {
			use windows::{Win32::System::LibraryLoader::GetModuleHandleW, core::PCWSTR};
			let loader = instance.win32.as_ref().ok_or_else(unsupported)?;
			// SAFETY: a null name asks for the process's own module, which
			// lives as long as the process.
			let module = unsafe { GetModuleHandleW(PCWSTR::null()) }.map_err(|e| {
				Error::CreateSurface(stencil_i18n::tr!("error.getmodulehandlew", e = e.to_string()))
			})?;
			let info = vk::Win32SurfaceCreateInfoKHR::default()
				.hinstance(module.0 as vk::HINSTANCE)
				.hwnd(hwnd.get());
			// SAFETY: the caller keeps the window alive.
			unsafe { loader.create_win32_surface(&info, None) }
		},
	}
	.map_err(|e| {
		Error::CreateSurface(stencil_i18n::tr!("error.vkcreate_surfacekhr", e = e.to_string()))
	})?;
	let handle = Arc::new(SurfaceHandle {
		core: Arc::clone(core),
		raw,
		incremental_present,
		#[cfg(target_os = "linux")]
		commits,
		#[cfg(target_os = "linux")]
		wire_paced,
	});
	let loader = instance.surface.as_ref().ok_or_else(unsupported)?;
	// SAFETY: the surface and physical device are live.
	let supported =
		unsafe { loader.get_physical_device_surface_support(core.physical, core.family, raw) };
	if !matches!(supported, Ok(true)) || core.swapchain.is_none() {
		return Err(Error::CreateSurface(
			stencil_i18n::tr!("error.the_device_s_queue_cannot_present_to_it").into_owned(),
		));
	}
	Ok(Surface { core: Arc::clone(core), handle, swapchain: None, hidden: false })
}

/// The contract's pacing of a present mode.
const fn pacing(mode: vk::PresentModeKHR) -> Option<Pacing> {
	match mode {
		vk::PresentModeKHR::FIFO => Some(Pacing::Fifo),
		vk::PresentModeKHR::MAILBOX => Some(Pacing::Mailbox),
		vk::PresentModeKHR::IMMEDIATE => Some(Pacing::Immediate),
		_ => None,
	}
}

/// The swapchain image count for `latency` frames waiting to be shown in
/// present `mode`, within the surface's `min` and `max` (0: no maximum).
/// Mailbox takes one more: the compositor holds the image on screen and the
/// one queued to replace it, and with only those two nothing is left to
/// draw into, nor anything newer to release them for.
pub fn image_count(latency: u32, mode: vk::PresentModeKHR, min: u32, max: u32) -> u32 {
	let spare = u32::from(mode == vk::PresentModeKHR::MAILBOX);
	let count = (latency + 1 + spare).max(min);
	if max == 0 { count } else { count.min(max) }
}

/// The composite alpha mode for an `opaque` swapchain (else premultiplied)
/// among `supported`.
pub fn composite_alpha(
	opaque: bool,
	supported: vk::CompositeAlphaFlagsKHR,
) -> vk::CompositeAlphaFlagsKHR {
	use vk::CompositeAlphaFlagsKHR as A;
	let order = if opaque {
		[A::OPAQUE, A::INHERIT, A::PRE_MULTIPLIED, A::POST_MULTIPLIED]
	} else {
		[A::PRE_MULTIPLIED, A::INHERIT, A::OPAQUE, A::POST_MULTIPLIED]
	};
	order
		.into_iter()
		.find(|&mode| supported.contains(mode))
		.unwrap_or(A::OPAQUE)
}

/// Whether a surface whose largest extent is `max` shows nowhere: a
/// minimized Win32 window's is 0 by 0, and no swapchain can have it.
pub const fn hidden(max: vk::Extent2D) -> bool {
	max.width == 0 || max.height == 0
}

impl Surface {
	#[cfg(target_os = "linux")]
	pub fn incremental_present(&self) -> bool {
		self.handle.incremental_present
	}

	/// The largest swapchain extent the surface takes now.
	fn area(&self) -> Option<vk::Extent2D> {
		let surfaces = self.core.instance.surface.as_ref()?;
		let (physical, raw) = (self.core.physical, self.handle.raw);
		// SAFETY: the surface and physical device are live.
		unsafe { surfaces.get_physical_device_surface_capabilities(physical, raw) }
			.ok()
			.map(|capabilities| capabilities.max_image_extent)
	}

	/// A semaphore for an acquire.
	fn semaphore(&self, state: &mut SwapState) -> Result<vk::Semaphore, vk::Result> {
		if let Some(semaphore) = state.free.pop() {
			return Ok(semaphore);
		}
		// SAFETY: the device is live.
		unsafe {
			self
				.core
				.raw
				.create_semaphore(&vk::SemaphoreCreateInfo::default(), None)
		}
	}

	/// The drawable of `swapchain`'s image `index`.
	fn drawable(swapchain: &Arc<Swapchain>, index: u32, semaphore: vk::Semaphore) -> Drawable {
		Drawable {
			texture: swapchain.images[index as usize].clone(),
			image:   Some((Arc::clone(swapchain), index, semaphore)),
			damage:  None,
		}
	}
}

impl backend::Surface<Vulkan> for Surface {
	fn caps(&self) -> SurfaceCaps {
		let empty = SurfaceCaps {
			formats:     Vec::new(),
			pacings:     vec![Pacing::Fifo],
			translucent: false,
		};
		let Some(loader) = &self.core.instance.surface else {
			return empty;
		};
		let (physical, raw) = (self.core.physical, self.handle.raw);
		// SAFETY: the surface and physical device are live.
		let (formats, modes, capabilities) = unsafe {
			(
				loader.get_physical_device_surface_formats(physical, raw),
				loader.get_physical_device_surface_present_modes(physical, raw),
				loader.get_physical_device_surface_capabilities(physical, raw),
			)
		};
		let mut caps = empty;
		for format in formats.unwrap_or_default() {
			if format.color_space == vk::ColorSpaceKHR::SRGB_NONLINEAR
				&& let Some(format) = conv::surface_format(format.format)
				&& !caps.formats.contains(&format)
			{
				caps.formats.push(format);
			}
		}
		for mode in modes.unwrap_or_default() {
			if let Some(pacing) = pacing(mode)
				&& !caps.pacings.contains(&pacing)
			{
				caps.pacings.push(pacing);
			}
		}
		// Windows' drivers present through the window's redirection surface,
		// which DWM composites opaque, and offer only opaque swapchains
		// there as a rule; the host made the window opaque anyway
		// (`translucent_windows`), so no driver's claim is taken.
		caps.translucent = !cfg!(windows)
			&& capabilities.is_ok_and(|capabilities| {
				capabilities
					.supported_composite_alpha
					.contains(vk::CompositeAlphaFlagsKHR::PRE_MULTIPLIED)
			});
		caps
	}

	fn configure(&mut self, config: &SurfaceConfig) -> Result<(), Error> {
		let core = Arc::clone(&self.core);
		if core.lost() {
			return Err(Core::gone("configure"));
		}
		let (Some(surfaces), Some(swapchains)) = (&core.instance.surface, &core.swapchain) else {
			return Err(Error::Gpu(
				stencil_i18n::tr!("error.the_device_does_not_present").into_owned(),
			));
		};
		// SAFETY: the surface and physical device are live.
		let capabilities = unsafe {
			surfaces.get_physical_device_surface_capabilities(core.physical, self.handle.raw)
		}
		.map_err(|e| core.error("surface capabilities", e))?;
		let format = conv::format(config.format, vk::Format::UNDEFINED);
		let mode = match config.pacing {
			Pacing::Fifo => vk::PresentModeKHR::FIFO,
			Pacing::Mailbox => vk::PresentModeKHR::MAILBOX,
			Pacing::Immediate => vk::PresentModeKHR::IMMEDIATE,
		};
		let (min, max) = (capabilities.min_image_extent, capabilities.max_image_extent);
		if hidden(max) {
			// The window shows nowhere: acquires answer `Occluded` until it
			// has an area again, then `Outdated` so it is configured anew.
			if let Some(old) = self.swapchain.take() {
				core.consume(&old);
			}
			self.hidden = true;
			return Ok(());
		}
		self.hidden = false;
		let extent = vk::Extent2D {
			width:  config.size[0].clamp(min.width, max.width.max(min.width)),
			height: config.size[1].clamp(min.height, max.height.max(min.height)),
		};
		let transform = if capabilities
			.supported_transforms
			.contains(vk::SurfaceTransformFlagsKHR::IDENTITY)
		{
			vk::SurfaceTransformFlagsKHR::IDENTITY
		} else {
			capabilities.current_transform
		};
		let old = self.swapchain.take();
		let after_suboptimal = old.as_ref().is_some_and(|old| old.state.lock().suboptimal);
		let info = vk::SwapchainCreateInfoKHR::default()
			.surface(self.handle.raw)
			.min_image_count(image_count(
				config.latency,
				mode,
				capabilities.min_image_count,
				capabilities.max_image_count,
			))
			.image_format(format)
			.image_color_space(vk::ColorSpaceKHR::SRGB_NONLINEAR)
			.image_extent(extent)
			.image_array_layers(1)
			.image_usage(vk::ImageUsageFlags::COLOR_ATTACHMENT)
			.image_sharing_mode(vk::SharingMode::EXCLUSIVE)
			.pre_transform(transform)
			.composite_alpha(composite_alpha(config.opaque, capabilities.supported_composite_alpha))
			.present_mode(mode)
			.clipped(true)
			.old_swapchain(
				old.as_ref()
					.map_or(vk::SwapchainKHR::null(), |old| old.handle.raw),
			);
		let created = {
			// The loader looks the device's record up to create a swapchain.
			let _records = LOADER_RECORDS.read();
			// SAFETY: `info` names a live surface and, when replacing, its last
			// swapchain, of which no drawable is out.
			unsafe { swapchains.create_swapchain(&info, None) }
		};
		// The old swapchain is retired either way.
		if let Some(old) = old {
			core.consume(&old);
		}
		let raw = created.map_err(|e| core.error("creating a swapchain", e))?;
		let handle =
			Arc::new(SwapHandle { core: Arc::clone(&core), raw, surface: Arc::clone(&self.handle) });
		// SAFETY: the swapchain is live.
		let images = unsafe { swapchains.get_swapchain_images(raw) }
			.map_err(|e| core.error("swapchain images", e))?;
		let size = [extent.width, extent.height];
		let mut textures = Vec::with_capacity(images.len());
		let mut present = Vec::with_capacity(images.len());
		for &image in &images {
			textures.push(Texture::swapchain(&core, &handle, image, format, size)?);
			// SAFETY: the device is live.
			match unsafe {
				core
					.raw
					.create_semaphore(&vk::SemaphoreCreateInfo::default(), None)
			} {
				Ok(semaphore) => present.push(semaphore),
				Err(e) => {
					for semaphore in present {
						// SAFETY: nothing used the semaphore.
						unsafe { core.raw.destroy_semaphore(semaphore, None) };
					}
					return Err(core.error("creating a semaphore", e));
				},
			}
		}
		let state = SwapState {
			rotated: capabilities.current_transform != transform,
			after_suboptimal,
			#[cfg(target_os = "linux")]
			upload_watchdog: self.handle.wire_paced.then(|| UploadWatchdog::new(size)),
			..SwapState::default()
		};
		self.swapchain = Some(Arc::new(Swapchain {
			core: Arc::clone(&core),
			handle,
			fresh: images.iter().map(|_| AtomicBool::new(true)).collect(),
			images: textures,
			present,
			transform,
			#[cfg(target_os = "linux")]
			generation: self
				.handle
				.commits
				.as_ref()
				.map_or(0, |gate| gate.generation()),
			state: Mutex::new(state),
		}));
		Ok(())
	}

	fn acquire(&mut self) -> Acquired<Drawable> {
		if self.hidden {
			return if self.area().is_some_and(hidden) {
				Acquired::Occluded
			} else {
				Acquired::Outdated
			};
		}
		let Some(swapchain) = self.swapchain.clone() else {
			return Acquired::Outdated;
		};
		#[cfg(target_os = "linux")]
		if let Some(commits) = &self.handle.commits {
			let Some(generation) = commits.acquire() else {
				return Acquired::Occluded;
			};
			if generation != swapchain.generation {
				return Acquired::Outdated;
			}
		}
		let Some(loader) = &self.core.swapchain else {
			return Acquired::Lost;
		};
		if self.core.lost() {
			return Acquired::Lost;
		}
		let mut state = swapchain.state.lock();
		if state.lost {
			return Acquired::Lost;
		}
		if state.outdated {
			return Acquired::Outdated;
		}
		if let Some((index, semaphore)) = state.held.pop() {
			return Acquired::Ready(Self::drawable(&swapchain, index, semaphore));
		}
		let semaphore = match self.semaphore(&mut state) {
			Ok(semaphore) => semaphore,
			Err(e) => {
				drop(state);
				self
					.core
					.faults
					.raise(self.core.error("creating a semaphore", e));
				return Acquired::Timeout;
			},
		};
		// SAFETY: the swapchain is live, the semaphore unsignaled with nothing
		// pending; the state lock keeps acquires of the swapchain apart.
		let acquired = unsafe {
			loader.acquire_next_image(
				swapchain.handle.raw,
				ACQUIRE_TIMEOUT_NS,
				semaphore,
				vk::Fence::null(),
			)
		};
		match acquired {
			Ok((index, false)) => {
				state.acquired();
				drop(state);
				Acquired::Ready(Self::drawable(&swapchain, index, semaphore))
			},
			Ok((index, true)) => {
				state.acquired();
				if !swapchain.turned(&mut state) {
					state.suboptimal();
				}
				drop(state);
				Acquired::Ready(Self::drawable(&swapchain, index, semaphore))
			},
			Err(vk::Result::TIMEOUT | vk::Result::NOT_READY) => {
				state.free.push(semaphore);
				#[cfg(target_os = "linux")]
				if let Some(watchdog) = &mut state.upload_watchdog {
					if watchdog.timed_out(Instant::now()) {
						tracing::warn!("software X11 swapchain stopped returning images; replacing it");
						state.outdated = true;
					}
					return Acquired::Timeout;
				}
				state.timeouts += 1;
				if state.timeouts >= TIMEOUTS_BEFORE_REPLACING {
					tracing::warn!(
						timeouts = state.timeouts,
						"no swapchain image in time; replacing the swapchain"
					);
					state.outdated = true;
				}
				Acquired::Timeout
			},
			Err(vk::Result::ERROR_OUT_OF_DATE_KHR) => {
				state.free.push(semaphore);
				state.outdated = true;
				Acquired::Outdated
			},
			Err(vk::Result::ERROR_SURFACE_LOST_KHR) => {
				state.free.push(semaphore);
				state.lost = true;
				Acquired::Lost
			},
			Err(e) => {
				state.free.push(semaphore);
				drop(state);
				self
					.core
					.faults
					.raise(self.core.error("acquiring an image", e));
				Acquired::Lost
			},
		}
	}
}

#[cfg(all(test, target_os = "linux"))]
mod upload_watchdog_tests {
	use super::*;

	#[test]
	fn a_slow_large_upload_does_not_trigger_replacement() {
		let start = Instant::now();
		let mut watchdog = UploadWatchdog::new([2560, 1440]);
		for step in 0..=60 {
			assert!(!watchdog.timed_out(start + Duration::from_millis(step * 500)));
		}
	}

	#[test]
	fn only_sustained_stalls_trigger_the_watchdog() {
		let mut watchdog = UploadWatchdog::new([800, 600]);
		let start = Instant::now();
		assert!(!watchdog.timed_out(start));
		let resumed = start + watchdog.budget;
		assert!(!watchdog.timed_out(resumed), "idle time counted as a stall");
		let steps = watchdog.budget.as_secs() * 2;
		for step in 1..steps {
			assert!(!watchdog.timed_out(resumed + Duration::from_millis(step * 500)));
		}
		assert!(watchdog.timed_out(resumed + watchdog.budget));
	}
}

#[cfg(test)]
impl Swapchain {
	/// A swapchain of one image with no window behind it: Vulkan ignores
	/// destroying its null handles.
	pub fn windowless(core: &Arc<Core>) -> Arc<Self> {
		let surface = Arc::new(SurfaceHandle {
			core: Arc::clone(core),
			raw: vk::SurfaceKHR::null(),
			incremental_present: false,
			#[cfg(target_os = "linux")]
			commits: None,
			#[cfg(target_os = "linux")]
			wire_paced: false,
		});
		let handle =
			Arc::new(SwapHandle { core: Arc::clone(core), raw: vk::SwapchainKHR::null(), surface });
		// SAFETY: the device is live.
		let present = unsafe {
			core
				.raw
				.create_semaphore(&vk::SemaphoreCreateInfo::default(), None)
		}
		.unwrap();
		Arc::new(Self {
			core: Arc::clone(core),
			handle,
			images: Vec::new(),
			present: vec![present],
			fresh: vec![AtomicBool::new(false)],
			transform: vk::SurfaceTransformFlagsKHR::IDENTITY,
			#[cfg(target_os = "linux")]
			generation: 0,
			state: Mutex::default(),
		})
	}

	/// Its image, standing in as `texture`, as acquired with `semaphore`.
	pub fn drawable(self: &Arc<Self>, texture: Texture, semaphore: vk::Semaphore) -> Drawable {
		Drawable { texture, image: Some((Arc::clone(self), 0, semaphore)), damage: None }
	}

	/// The semaphores the next acquire may take or a drop destroys.
	pub fn free(&self) -> Vec<vk::Semaphore> {
		self.state.lock().free.clone()
	}
}

#[cfg(test)]
mod tests {
	use ash::vk::{CompositeAlphaFlagsKHR as A, Extent2D};

	use super::{SwapState, composite_alpha, hidden, image_count};

	#[test]
	fn a_window_without_area_takes_no_swapchain() {
		assert!(hidden(Extent2D { width: 0, height: 0 }));
		assert!(hidden(Extent2D { width: 640, height: 0 }));
		assert!(!hidden(Extent2D { width: 1, height: 1 }));
		// Wayland leaves the size to the swapchain, up to the device's limit.
		assert!(!hidden(Extent2D { width: 16384, height: 16384 }));
	}

	#[test]
	fn a_suboptimal_swapchain_is_replaced_once_and_its_replacement_kept() {
		let mut first = SwapState::default();
		first.suboptimal();
		assert!(first.outdated, "the first suboptimal report replaces the swapchain");
		// A window system that calls every swapchain suboptimal would
		// otherwise replace one per frame.
		let mut replacement =
			SwapState { after_suboptimal: first.suboptimal, ..SwapState::default() };
		replacement.suboptimal();
		assert!(!replacement.outdated, "the replacement stays");
	}

	#[test]
	fn latency_is_the_images_waiting_beside_the_one_drawn() {
		use ash::vk::PresentModeKHR as M;
		assert_eq!(image_count(2, M::FIFO, 2, 0), 3);
		assert_eq!(image_count(1, M::FIFO, 3, 8), 3);
		assert_eq!(image_count(3, M::FIFO, 2, 3), 3);
		// Mailbox keeps an image free beside the two the compositor holds.
		assert_eq!(image_count(1, M::MAILBOX, 2, 0), 3);
		assert_eq!(image_count(3, M::MAILBOX, 2, 4), 4);
	}

	#[test]
	fn translucent_swapchains_composite_premultiplied_where_offered() {
		assert_eq!(composite_alpha(false, A::OPAQUE | A::PRE_MULTIPLIED), A::PRE_MULTIPLIED);
		assert_eq!(composite_alpha(true, A::OPAQUE | A::PRE_MULTIPLIED), A::OPAQUE);
		// Android offers opaque and inherit.
		assert_eq!(composite_alpha(false, A::OPAQUE | A::INHERIT), A::INHERIT);
		assert_eq!(composite_alpha(true, A::INHERIT), A::INHERIT);
	}
}
