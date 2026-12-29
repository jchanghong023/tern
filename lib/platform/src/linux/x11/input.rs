//! Input on X11: `XInput` 2 pointer, wheel, touch and gesture events and the
//! keyboard through XKB, translated into the window core's calls.
//!
//! Pointers come from the master pointer's `XInput` 2 events. Wheels and
//! touchpads scroll through their scroll valuators (smooth scrolling): the
//! change of a valuator over its increment is a wheel notch, which touchpads
//! report as precise travel ([`TOUCHPAD_POINTS`] per notch, as libinput's
//! default scroll distance) and wheels as notches; the emulated buttons
//! 4–7 that accompany them are ignored, and are a wheel only for devices
//! without valuators. Leaving the window while a button is held is the
//! implicit grab's, not a leave (Wayland keeps the pointer focus there too).
//! Keys are `XInput` 2 key events (their repeat flag marks the server's
//! repeats); keys other clients send (`XSendEvent`, as text expanders and
//! `xdotool --window` type) are core events, which `XInput` 2 never carries,
//! and type with the modifiers and layout they name. Focus comes from the
//! core focus events, modifiers and layouts from XKB's
//! state notifications, applied to the xkbcommon keymap libxkbcommon-x11
//! reads from the server (and reads again when the keyboard or its mapping
//! changes), or without it to the layout the server names in
//! `_XKB_RULES_NAMES`. The global input monitor listens to the master
//! devices' raw key presses and button presses on the root window, which
//! arrive whichever client has the focus or the pointer.
//!
//! The CentOS 7 package can fall back to core X11 when the server lacks
//! `XInput` 2.2: keys still use XIM and use XKB when available; without
//! XKB the core keyboard mapping identifies the dedicated arrow keys.
//! The pointer has discrete wheel buttons but no touch, gestures, or raw
//! global events.

use std::{cell::RefCell, collections::HashMap, rc::Rc};

use x11rb::{
	connection::{Connection as _, RequestConnection as _},
	errors::{ConnectionError, ReplyError},
	protocol::{
		ErrorKind, Event,
		xinput::{
			self, ChangeReason, ConnectionExt as _, Device, DeviceClassData, DeviceType, Fp3232,
			GesturePinchEventFlags, GestureSwipeEventFlags, KeyEventFlags, NotifyMode,
			PointerEventFlags, ScrollType, XIEventMask,
		},
		xkb::{self, ConnectionExt as _},
		xproto::{self, AtomEnum, ConnectionExt as _, NotifyDetail, Window},
	},
	xcb_ffi::XCBConnection,
};
use xkbcommon_dl::keysyms;

use super::{CENTOS7_CORE, Conn, raw};
#[cfg(feature = "global-input")]
use crate::GlobalInput;
use crate::{
	DVec2, Key, ScrollPhase, keycodes,
	linux::{
		keyboard::{Keyboard, Names, StateFrom},
		shared::{Axes, Shared, Touch},
		web::engine::TouchPhase,
		window::Win,
	},
};

/// Points of precise scroll per notch of a touchpad's scroll valuator
/// (libinput's default scroll distance: 15 px of finger travel).
const TOUCHPAD_POINTS: f64 = 15.0;
/// Points a wheel notch scrolls in [`GlobalInput::Scroll`] (a wheel line,
/// as the macOS and Windows monitors count it).
#[cfg(feature = "global-input")]
const GLOBAL_NOTCH: f64 = 40.0;
/// `XInput` 2.4's gesture events (pinch 27–29, swipe 30–32) as bits of an
/// event mask's first and second words: x11rb's [`XIEventMask`] stops at
/// event 26.
const GESTURES: [u32; 2] = [0b1_1111 << 27, 1];

/// A scroll valuator of a device.
#[derive(Clone, Copy, Debug)]
struct ScrollAxis {
	/// The valuator's number.
	number:     u16,
	/// It scrolls horizontally.
	horizontal: bool,
	/// The change of one notch.
	increment:  f64,
	/// Its last value (`None`: unknown, the next one only sets it).
	last:       Option<f64>,
}

/// A slave pointer device's scrolling.
#[derive(Clone, Debug, Default)]
struct Scroller {
	/// Its scroll valuators.
	axes:     Vec<ScrollAxis>,
	/// It is a touchpad (precise scrolling).
	touchpad: bool,
}

/// The core X11 server's keysym rows, indexed by the server's keycode.
struct CoreKeymap {
	first: u8,
	width: usize,
	syms:  Vec<u32>,
}

impl CoreKeymap {
	fn read(xcb: &XCBConnection) -> Option<Self> {
		let setup = xcb.setup();
		let first = setup.min_keycode;
		let count = setup.max_keycode - first + 1;
		let reply = xcb.get_keyboard_mapping(first, count).ok()?.reply().ok()?;
		Some(Self { first, width: reply.keysyms_per_keycode.into(), syms: reply.keysyms })
	}

	/// Only take dedicated arrows: every populated level names the same
	/// direction. In particular, don't treat a keypad digit as an arrow
	/// when Num Lock is on or override a key that types text in another layout.
	fn arrow(&self, keycode: u8) -> Option<(Key, u32)> {
		let start = usize::from(keycode.checked_sub(self.first)?) * self.width;
		let (&sym, levels) = self.syms.get(start..start + self.width)?.split_first()?;
		let key = match sym {
			keysyms::Left => Key::Left,
			keysyms::Right => Key::Right,
			keysyms::Up => Key::Up,
			keysyms::Down => Key::Down,
			_ => return None,
		};
		levels
			.iter()
			.all(|&level| level == 0 || level == sym)
			.then_some((key, sym))
	}
}

/// The server's input protocol and device state.
pub struct Input {
	/// The negotiated `XInput` version, or `None` for core input.
	version:     Option<(u16, u16)>,
	/// The server's mapping for the legacy path without XKB.
	core_keymap: RefCell<Option<CoreKeymap>>,
	/// The master pointer's device id, used only with `XInput`.
	pointer:     u16,
	/// Pointer devices' scroll valuators, by device id.
	devices:     RefCell<HashMap<u16, Scroller>>,
}

impl Input {
	/// Sets up `XInput` 2 (2.2 at least, for touch; 2.4 adds gestures) and
	/// XKB's state and keymap notifications on `root`.
	///
	/// # Errors
	/// `XInput` negotiation failed and the server cannot use core fallback.
	pub fn new(xcb: &XCBConnection, root: Window) -> Result<Self, String> {
		let version = xi2_version(xcb)?;
		let pointer = if version.is_some() {
			let pointer = master_pointer(xcb);
			let _ = xcb.xinput_xi_select_events(root, &[xinput::EventMask {
				deviceid: Device::ALL.into(),
				mask:     vec![XIEventMask::HIERARCHY | XIEventMask::DEVICE_CHANGED],
			}]);
			pointer
		} else {
			tracing::info!("XInput 2.2 unavailable; using core X11 input");
			0
		};
		if xcb.xkb_use_extension(1, 0).is_ok() {
			let events = xkb::EventType::NEW_KEYBOARD_NOTIFY
				| xkb::EventType::MAP_NOTIFY
				| xkb::EventType::STATE_NOTIFY;
			let _ = xcb.xkb_select_events(
				xkb::ID::USE_CORE_KBD.into(),
				xkb::EventType::from(0u16),
				events,
				xkb::MapPart::from(0xffu16),
				xkb::MapPart::from(0xffu16),
				&xkb::SelectEventsAux::new(),
			);
		}
		let input = Self {
			version,
			core_keymap: RefCell::new(None),
			pointer,
			devices: RefCell::new(HashMap::new()),
		};
		if input.uses_xi2() {
			input.scan(xcb);
		}
		Ok(input)
	}

	/// Whether this connection uses `XInput` 2 rather than core input.
	pub const fn uses_xi2(&self) -> bool {
		self.version.is_some()
	}

	/// The negotiated `XInput` version, if used.
	pub const fn version(&self) -> Option<(u16, u16)> {
		self.version
	}

	/// The master pointer's device id.
	pub const fn pointer(&self) -> u16 {
		self.pointer
	}

	/// Asks for `window`'s pointer, key, touch and (`XInput` 2.4) gesture
	/// events from the master devices.
	pub fn select(&self, xcb: &XCBConnection, window: Window) {
		let Some(version) = self.version else {
			return;
		};
		let base = XIEventMask::BUTTON_PRESS
			| XIEventMask::BUTTON_RELEASE
			| XIEventMask::MOTION
			| XIEventMask::ENTER
			| XIEventMask::LEAVE
			| XIEventMask::KEY_PRESS
			| XIEventMask::KEY_RELEASE
			| XIEventMask::TOUCH_BEGIN
			| XIEventMask::TOUCH_UPDATE
			| XIEventMask::TOUCH_END;
		let mask = if version >= (2, 4) {
			vec![base | XIEventMask::from(GESTURES[0]), XIEventMask::from(GESTURES[1])]
		} else {
			vec![base]
		};
		let _ = xcb.xinput_xi_select_events(window, &[xinput::EventMask {
			deviceid: Device::ALL_MASTER.into(),
			mask,
		}]);
	}

	/// Reads every slave pointer's scroll valuators and their values.
	fn scan(&self, xcb: &XCBConnection) {
		let Some(reply) = xcb
			.xinput_xi_query_device(Device::ALL)
			.ok()
			.and_then(|cookie| cookie.reply().ok())
		else {
			return;
		};
		let mut devices = HashMap::new();
		for info in reply.infos {
			if info.type_ != DeviceType::SLAVE_POINTER && info.type_ != DeviceType::FLOATING_SLAVE {
				continue;
			}
			let name = String::from_utf8_lossy(&info.name).to_lowercase();
			let touchpad = ["touchpad", "trackpad", "synaptics", "glidepoint"]
				.iter()
				.any(|kind| name.contains(kind));
			let device = Scroller { axes: scroll_axes(&info.classes), touchpad };
			if !device.axes.is_empty() {
				devices.insert(info.deviceid, device);
			}
		}
		tracing::debug!(scrollers = devices.len(), "pointer devices read");
		*self.devices.borrow_mut() = devices;
	}

	/// The scroll of valuators `values` (by number) of `device`, in notches,
	/// and whether the device is a touchpad; `None` when none of them is a
	/// scroll valuator of a known device.
	fn scrolled(&self, device: u16, values: &[(u16, f64)]) -> Option<(f64, f64, bool)> {
		let mut devices = self.devices.borrow_mut();
		let device = devices.get_mut(&device)?;
		let (mut dx, mut dy, mut any) = (0.0, 0.0, false);
		for axis in &mut device.axes {
			let Some(&(_, value)) = values.iter().find(|(number, _)| *number == axis.number) else {
				continue;
			};
			any = true;
			let Some(last) = axis.last.replace(value) else {
				continue;
			};
			if axis.increment != 0.0 {
				let notches = (value - last) / axis.increment;
				if axis.horizontal {
					dx += notches;
				} else {
					dy += notches;
				}
			}
		}
		any.then_some((dx, dy, device.touchpad))
	}

	/// Re-reads the current valuator values of the scrolling devices: what
	/// they scrolled outside the window must not count once the pointer is
	/// back.
	fn reset(&self, xcb: &XCBConnection) {
		let Some(reply) = xcb
			.xinput_xi_query_device(Device::ALL)
			.ok()
			.and_then(|cookie| cookie.reply().ok())
		else {
			return;
		};
		let mut devices = self.devices.borrow_mut();
		for info in reply.infos {
			if let Some(device) = devices.get_mut(&info.deviceid) {
				refresh_values(device, &info.classes);
			}
		}
	}
}

/// Core input is only for the compatibility package, and only when the
/// extension is absent, too old, or explicitly rejects `XIQueryVersion`.
fn xi2_version(xcb: &XCBConnection) -> Result<Option<(u16, u16)>, String> {
	let Some(extension) = xcb
		.extension_information(xinput::X11_EXTENSION_NAME)
		.map_err(|err| format!("the X server lacks XInput 2: {err}"))?
	else {
		return if CENTOS7_CORE {
			Ok(None)
		} else {
			Err(format!("the X server lacks XInput 2: {}", ConnectionError::UnsupportedExtension))
		};
	};
	let reply = match xcb
		.xinput_xi_query_version(2, 4)
		.map_err(|err| format!("the X server lacks XInput 2: {err}"))?
		.reply()
	{
		Ok(reply) => reply,
		Err(ReplyError::X11Error(err))
			if CENTOS7_CORE
				&& err.error_kind == ErrorKind::Request
				&& err.major_opcode == extension.major_opcode
				&& err.minor_opcode == u16::from(xinput::XI_QUERY_VERSION_REQUEST) =>
		{
			return Ok(None);
		},
		Err(err) => return Err(format!("the X server lacks XInput 2: {err}")),
	};
	let version = (reply.major_version, reply.minor_version);
	if version >= (2, 2) {
		Ok(Some(version))
	} else if CENTOS7_CORE {
		Ok(None)
	} else {
		Err(format!("the X server speaks XInput {}.{}; the host needs 2.2", version.0, version.1))
	}
}

/// The master pointer the server pairs with this client: its client pointer
/// once set, else the first master pointer (a fresh connection has none set
/// yet), else the core pointer's usual id 2.
fn master_pointer(xcb: &XCBConnection) -> u16 {
	let client = xcb
		.xinput_xi_get_client_pointer(x11rb::NONE)
		.ok()
		.and_then(|cookie| cookie.reply().ok())
		.filter(|reply| reply.set && reply.deviceid != 0)
		.map(|reply| reply.deviceid);
	client
		.or_else(|| {
			let reply = xcb
				.xinput_xi_query_device(Device::ALL_MASTER)
				.ok()?
				.reply()
				.ok()?;
			reply
				.infos
				.iter()
				.find(|info| info.type_ == DeviceType::MASTER_POINTER)
				.map(|info| info.deviceid)
		})
		.unwrap_or(2)
}

/// The scroll valuators among `classes`, with their current values.
fn scroll_axes(classes: &[xinput::DeviceClass]) -> Vec<ScrollAxis> {
	let axes = classes
		.iter()
		.filter_map(|class| match &class.data {
			DeviceClassData::Scroll(scroll) => Some(ScrollAxis {
				number:     scroll.number,
				horizontal: scroll.scroll_type == ScrollType::HORIZONTAL,
				increment:  fixed32(scroll.increment),
				last:       None,
			}),
			_ => None,
		})
		.collect();
	let mut device = Scroller { axes, touchpad: false };
	refresh_values(&mut device, classes);
	device.axes
}

/// Sets `device`'s scroll valuators to their values among `classes`.
fn refresh_values(device: &mut Scroller, classes: &[xinput::DeviceClass]) {
	for class in classes {
		if let DeviceClassData::Valuator(valuator) = &class.data
			&& let Some(axis) = device.axes.iter_mut().find(|a| a.number == valuator.number)
		{
			axis.last = Some(fixed32(valuator.value));
		}
	}
}

/// A 32.32 fixed-point value.
fn fixed32(value: Fp3232) -> f64 {
	f64::from(value.integral) + f64::from(value.frac) / 4_294_967_296.0
}

/// A 16.16 fixed-point value.
fn fixed16(value: i32) -> f64 {
	f64::from(value) / 65536.0
}

/// The valuators set in `mask` with their `values`, by number.
fn valuators(mask: &[u32], values: &[Fp3232]) -> Vec<(u16, f64)> {
	let mut set = Vec::new();
	let mut values = values.iter();
	for (word, bits) in mask.iter().enumerate() {
		for bit in 0..32 {
			if bits & (1 << bit) != 0 {
				let Some(&value) = values.next() else {
					return set;
				};
				set.push(((word * 32 + bit) as u16, fixed32(value)));
			}
		}
	}
	set
}

/// The evdev code of X button `button` (1 left, 2 middle, 3 right, 8 back,
/// 9 forward).
const fn evdev_button(button: u32) -> Option<u32> {
	match button {
		1 => Some(0x110),
		2 => Some(0x112),
		3 => Some(0x111),
		8 => Some(0x113),
		9 => Some(0x114),
		_ => None,
	}
}

/// The notches of wheel button `button` with the DOM sign.
const fn wheel_notches(button: u32) -> Option<(f64, f64)> {
	match button {
		4 => Some((0.0, -1.0)),
		5 => Some((0.0, 1.0)),
		6 => Some((-1.0, 0.0)),
		7 => Some((1.0, 0.0)),
		_ => None,
	}
}

/// The scroll of a raw wheel press, in points with the DOM sign.
#[cfg(feature = "global-input")]
fn global_scroll(button: u32) -> Option<GlobalInput> {
	let (dx, dy) = wheel_notches(button)?;
	Some(GlobalInput::Scroll { dx: dx * GLOBAL_NOTCH, dy: dy * GLOBAL_NOTCH })
}

/// Starts (`on`) or stops delivering the master devices' raw key and
/// button presses on `root`: every key down and wheel notch on the display,
/// whichever window has the focus or the pointer.
#[cfg(feature = "global-input")]
pub fn monitor(xcb: &XCBConnection, root: Window, on: bool) {
	let mask = if on {
		XIEventMask::RAW_KEY_PRESS | XIEventMask::RAW_BUTTON_PRESS
	} else {
		XIEventMask::from(0u32)
	};
	let _ = xcb.xinput_xi_select_events(root, &[xinput::EventMask {
		deviceid: Device::ALL_MASTER.into(),
		mask:     vec![mask],
	}]);
	tracing::debug!(on, "global input monitor");
}

/// The keyboard of the X server's core keyboard, read through
/// libxkbcommon-x11, else the layout the server names (its masks are core
/// modifiers either way). Without XKB, the compatibility path also reads
/// the core mapping, whose keycodes need not follow evdev.
pub fn keyboard(x: &Conn) -> Keyboard {
	let keyboard = Keyboard::from_x11(raw(x.xcb));
	if !x.input.uses_xi2() {
		*x.input.core_keymap.borrow_mut() = if keyboard.is_none() {
			CoreKeymap::read(x.xcb)
		} else {
			None
		};
	}
	keyboard.unwrap_or_else(|| {
		let names = x
			.xcb
			.get_property(false, x.root, x.atom("_XKB_RULES_NAMES"), AtomEnum::STRING, 0, 1024)
			.ok()
			.and_then(|cookie| cookie.reply().ok())
			.map_or_default(|reply| Names::from_x11(&reply.value));
		Keyboard::fallback(&names, StateFrom::Server)
	})
}

/// The window an event to `window` is for, and its position in points.
fn target(x: &Conn, shared: &Shared, window: Window, ex: i32, ey: i32) -> Option<(Rc<Win>, DVec2)> {
	let win = Conn::window_of(shared, window)?;
	let scale = x.scale.get();
	Some((win, DVec2::new(fixed16(ex), fixed16(ey)) / scale))
}

/// The target and position of a core pointer event, in window points.
fn core_target(
	x: &Conn,
	shared: &Shared,
	window: Window,
	ex: i16,
	ey: i16,
) -> Option<(Rc<Win>, DVec2)> {
	let win = Conn::window_of(shared, window)?;
	Some((win, DVec2::new(f64::from(ex), f64::from(ey)) / x.scale.get()))
}

fn button(win: &Win, pos: DVec2, detail: u32, pressed: bool, time: u32, discrete_wheel: bool) {
	win.shared.seat.pointer_pos.set(pos);
	if let Some(code) = evdev_button(detail) {
		win.webviews.button_at(win, pos, code, pressed);
	} else if pressed
		&& discrete_wheel
		&& let Some((dx, dy)) = wheel_notches(detail)
	{
		scroll(win, wheel(dx, dy, time));
	}
}

fn enter(x: &Conn, win: &Win, pos: DVec2, ungrab: bool, inferior: bool) {
	let seat = &win.shared.seat;
	let held = seat.buttons.get() != 0 || win.webviews.pressed();
	if held && !ungrab {
		return;
	}
	// Back from a child window: the pointer never left the toplevel.
	let entered = !inferior;
	if entered && x.input.uses_xi2() {
		x.input.reset(x.xcb);
	}
	seat.pointer_focus.set(Some(win.id));
	win.webviews.pointer_at(win, pos, entered);
}

fn leave(win: &Win, ungrab: bool, inferior: bool) {
	let seat = &win.shared.seat;
	// The implicit grab retains focus until the held button is released.
	let held = seat.buttons.get() != 0 || win.webviews.pressed();
	if (held && !ungrab) || inferior {
		return;
	}
	if seat.pointer_focus.get() == Some(win.id) {
		seat.pointer_focus.set(None);
	}
	seat.buttons.set(0);
	if win.webviews.pointing() {
		win.webviews.pointer_leave(win);
	} else {
		win.pointer_leave();
	}
}

/// Handles an input event (or one the host does not use).
pub fn handle(x: &Conn, shared: &Rc<Shared>, event: Event, core_repeat: bool) {
	let seat = &shared.seat;
	match event {
		Event::XinputKeyPress(e) | Event::XinputKeyRelease(e) => {
			x.time.set(e.time);
			let Some(win) = Conn::window_of(shared, e.event) else {
				return;
			};
			let down = e.event_type == xinput::KEY_PRESS_EVENT;
			let repeat = down && e.flags.contains(KeyEventFlags::KEY_REPEAT);
			if down {
				restore_focus(shared, &win, e.event);
			}
			if x.ime.filter_key(x, &e, down, repeat) {
				return;
			}
			win.key(e.detail.saturating_sub(8), down, repeat);
		},
		// The keyboard's own keys reach a window taking `XInput` keys as
		// `XInput` events; core key events count only when another client
		// sent them.
		Event::KeyPress(e) | Event::KeyRelease(e) if sent(&e) => sent_key(x, shared, &e),
		Event::KeyPress(e) | Event::KeyRelease(e) if !x.input.uses_xi2() => {
			core_key(x, shared, &e, core_repeat);
		},
		Event::ButtonPress(e) | Event::ButtonRelease(e) if !x.input.uses_xi2() => {
			let pressed = e.response_type & 0x7f == xproto::BUTTON_PRESS_EVENT;
			if pressed {
				x.time.set(e.time);
			}
			if let Some((win, pos)) = core_target(x, shared, e.event, e.event_x, e.event_y) {
				with_core_state(shared, e.state.into(), || {
					button(&win, pos, u32::from(e.detail), pressed, e.time, true);
				});
			}
		},
		Event::MotionNotify(e) if !x.input.uses_xi2() => {
			if let Some((win, pos)) = core_target(x, shared, e.event, e.event_x, e.event_y) {
				with_core_state(shared, e.state.into(), || win.webviews.pointer_at(&win, pos, false));
			}
		},
		Event::EnterNotify(e) if !x.input.uses_xi2() => {
			if let Some((win, pos)) = core_target(x, shared, e.event, e.event_x, e.event_y) {
				with_core_state(shared, e.state.into(), || {
					enter(
						x,
						&win,
						pos,
						e.mode == xproto::NotifyMode::UNGRAB,
						e.detail == NotifyDetail::INFERIOR,
					);
				});
			}
		},
		Event::LeaveNotify(e) if !x.input.uses_xi2() => {
			if let Some(win) = Conn::window_of(shared, e.event) {
				leave(&win, e.mode == xproto::NotifyMode::UNGRAB, e.detail == NotifyDetail::INFERIOR);
			}
		},
		Event::XinputButtonPress(e) | Event::XinputButtonRelease(e) => {
			let pressed = e.event_type == xinput::BUTTON_PRESS_EVENT;
			if pressed {
				x.time.set(e.time);
			}
			let Some((win, pos)) = target(x, shared, e.event, e.event_x, e.event_y) else {
				return;
			};
			// Wheels with valuators already scroll through their motion events.
			let discrete_wheel = !e.flags.contains(PointerEventFlags::POINTER_EMULATED);
			button(&win, pos, e.detail, pressed, e.time, discrete_wheel);
		},
		Event::XinputMotion(e) => {
			let Some((win, pos)) = target(x, shared, e.event, e.event_x, e.event_y) else {
				return;
			};
			let values = valuators(&e.valuator_mask, &e.axisvalues);
			let scrolled = x.input.scrolled(e.sourceid, &values);
			if seat.pointer_pos.get() != pos || scrolled.is_none() {
				win.webviews.pointer_at(&win, pos, false);
			}
			if let Some((dx, dy, touchpad)) = scrolled
				&& (dx != 0.0 || dy != 0.0)
			{
				let axes = if touchpad {
					Axes {
						dx: dx * TOUCHPAD_POINTS,
						dy: dy * TOUCHPAD_POINTS,
						any: true,
						time: Some(e.time),
						..Axes::default()
					}
				} else {
					wheel(dx, dy, e.time)
				};
				scroll(&win, axes);
			}
		},
		Event::XinputEnter(e) => {
			let Some((win, pos)) = target(x, shared, e.event, e.event_x, e.event_y) else {
				return;
			};
			enter(
				x,
				&win,
				pos,
				e.mode == NotifyMode::UNGRAB,
				e.detail == xinput::NotifyDetail::INFERIOR,
			);
		},
		Event::XinputLeave(e) => {
			let Some(win) = Conn::window_of(shared, e.event) else {
				return;
			};
			leave(&win, e.mode == NotifyMode::UNGRAB, e.detail == xinput::NotifyDetail::INFERIOR);
		},
		Event::XinputTouchBegin(e) => {
			x.time.set(e.time);
			if let Some((win, pos)) = target(x, shared, e.event, e.event_x, e.event_y)
				&& !win.webviews.touch_down_at(&win, e.detail as i32, pos)
			{
				win.touch_down(e.detail as i32, pos);
			}
		},
		Event::XinputTouchUpdate(e) => {
			let scale = x.scale.get();
			let pos = DVec2::new(fixed16(e.event_x), fixed16(e.event_y)) / scale;
			let id = e.detail as i32;
			let touch = {
				let mut touches = seat.touches.borrow_mut();
				let Some(touch) = touches.iter_mut().find(|t| t.id == id) else {
					return;
				};
				touch.pos = pos;
				*touch
			};
			if let Some(win) = shared.window(touch.window) {
				match touch.web {
					Some((view, _)) => win
						.webviews
						.touch_at(&win, view, id, TouchPhase::Motion, pos),
					None => win.touch_motion(touch),
				}
			}
		},
		Event::XinputTouchEnd(e) => {
			let id = e.detail as i32;
			let touch: Option<Touch> = {
				let mut touches = seat.touches.borrow_mut();
				touches
					.iter()
					.position(|t| t.id == id)
					.map(|at| touches.remove(at))
			};
			if let Some(touch) = touch
				&& let Some(win) = shared.window(touch.window)
			{
				match touch.web {
					Some((view, _)) => {
						win.webviews
							.touch_at(&win, view, id, TouchPhase::Up, touch.pos);
					},
					None => win.touch_up(touch),
				}
			}
		},
		Event::XinputGesturePinchBegin(e) => {
			if let Some(win) = Conn::window_of(shared, e.event) {
				win.pinch(ScrollPhase::Began, 1.0, 0.0);
			}
		},
		Event::XinputGesturePinchUpdate(e) => {
			if let Some(win) = Conn::window_of(shared, e.event) {
				let rotation = seat.pinch_rotation.get() + fixed16(e.delta_angle);
				win.pinch(ScrollPhase::Changed, fixed16(e.scale), rotation);
			}
		},
		Event::XinputGesturePinchEnd(e) => {
			if let Some(win) = Conn::window_of(shared, e.event) {
				let phase = if e
					.flags
					.contains(GesturePinchEventFlags::GESTURE_PINCH_CANCELLED)
				{
					ScrollPhase::Canceled
				} else {
					ScrollPhase::Ended
				};
				win.pinch(phase, 1.0, 0.0);
			}
		},
		Event::XinputGestureSwipeBegin(e) => {
			seat.swipe_fingers.set(e.detail);
			if e.detail == 3
				&& let Some(win) = Conn::window_of(shared, e.event)
			{
				win.swipe(ScrollPhase::Began, 0.0, 0.0);
			}
		},
		Event::XinputGestureSwipeUpdate(e) => {
			if seat.swipe_fingers.get() == 3
				&& let Some(win) = Conn::window_of(shared, e.event)
			{
				let scale = x.scale.get();
				win.swipe(ScrollPhase::Changed, fixed16(e.delta_x) / scale, fixed16(e.delta_y) / scale);
			}
		},
		Event::XinputGestureSwipeEnd(e) => {
			if seat.swipe_fingers.replace(0) == 3
				&& let Some(win) = Conn::window_of(shared, e.event)
			{
				let phase = if e
					.flags
					.contains(GestureSwipeEventFlags::GESTURE_SWIPE_CANCELLED)
				{
					ScrollPhase::Canceled
				} else {
					ScrollPhase::Ended
				};
				win.swipe(phase, 0.0, 0.0);
			}
		},
		// The global input monitor: never the key's identity.
		#[cfg(feature = "global-input")]
		Event::XinputRawKeyPress(_) => shared.global_input(GlobalInput::KeyDown),
		#[cfg(feature = "global-input")]
		Event::XinputRawButtonPress(e) => {
			if let Some(input) = global_scroll(e.detail) {
				shared.global_input(input);
			}
		},
		Event::XinputHierarchy(_) if x.input.uses_xi2() => x.input.scan(x.xcb),
		Event::XinputDeviceChanged(e) if x.input.uses_xi2() => {
			if e.reason == ChangeReason::SLAVE_SWITCH
				&& let Some(device) = x.input.devices.borrow_mut().get_mut(&e.sourceid)
			{
				refresh_values(device, &e.classes);
			} else if e.reason != ChangeReason::SLAVE_SWITCH {
				x.input.scan(x.xcb);
			}
		},
		Event::FocusIn(e) => focus(shared, e.event, e.detail, true),
		Event::FocusOut(e) => focus(shared, e.event, e.detail, false),
		Event::XkbStateNotify(e) => {
			let held = seat.xkb.borrow().as_ref().map(|xkb| {
				xkb.set_modifiers(
					[u32::from(e.base_mods), u32::from(e.latched_mods), u32::from(e.locked_mods)],
					[e.base_group as u32, e.latched_group as u32, u32::from(e.locked_group)],
				);
				xkb.held()
			});
			if let Some(held) = held {
				seat.held.set(held);
			}
		},
		Event::XkbNewKeyboardNotify(_) | Event::XkbMapNotify(_) => {
			tracing::debug!("keyboard mapping changed");
			*seat.xkb.borrow_mut() = Some(keyboard(x));
		},
		Event::MappingNotify(e)
			if !x.input.uses_xi2()
				&& matches!(e.request, xproto::Mapping::MODIFIER | xproto::Mapping::KEYBOARD) =>
		{
			*seat.xkb.borrow_mut() = Some(keyboard(x));
		},
		_ => {},
	}
}

const fn sent(e: &xproto::KeyPressEvent) -> bool {
	e.response_type & 0x80 != 0
}

/// Core autorepeat comes as an adjacent release and press of the same key
/// with the same server time. A client-sent press is never such a repeat.
const fn repeats(release: &xproto::KeyReleaseEvent, press: &xproto::KeyPressEvent) -> bool {
	!sent(press)
		&& release.detail == press.detail
		&& release.time == press.time
		&& release.event == press.event
}

/// Folds a core repeat before dispatch, so drag and drop and XIM still
/// receive the resulting press through their normal event path.
pub(super) fn core_repeat(
	x: &Conn,
	release: &xproto::KeyReleaseEvent,
) -> Option<xproto::KeyPressEvent> {
	if sent(release) {
		return None;
	}
	let next = x.next_event()?;
	if let Event::KeyPress(press) = &next
		&& repeats(release, press)
	{
		return Some(*press);
	}
	x.backlog.borrow_mut().push_front(next);
	None
}

fn core_key(x: &Conn, shared: &Shared, e: &xproto::KeyPressEvent, repeat: bool) {
	let down = e.response_type == xproto::KEY_PRESS_EVENT;
	x.time.set(e.time);
	let Some(win) = Conn::window_of(shared, e.event) else {
		return;
	};
	if down {
		restore_focus(shared, &win, e.event);
	}
	if !x.ime.filter_core_key(x, e, down, repeat) {
		dispatch_core_key(x, shared, &win, e.detail, e.state.into(), down, repeat);
	}
}

/// A key event another client sent (`XSendEvent`): types into the window it
/// names, else the focused one, with the modifiers and layout of its state,
/// which the keyboard's own state (the server's) does not reflect.
fn sent_key(x: &Conn, shared: &Shared, e: &xproto::KeyPressEvent) {
	let seat = &shared.seat;
	let Some(win) = Conn::window_of(shared, e.event)
		.or_else(|| seat.keyboard_focus.get().and_then(|id| shared.window(id)))
	else {
		return;
	};
	let down = e.response_type & 0x7f == xproto::KEY_PRESS_EVENT;
	dispatch_core_key(x, shared, &win, e.detail, e.state.into(), down, false);
}

/// Dispatches a core key directly or after XIM returned it. XIM sees the
/// original server keycode; the window receives a canonical arrow only
/// when the core mapping supplies one in place of the assumed evdev code.
pub(super) fn dispatch_core_key(
	x: &Conn,
	shared: &Shared,
	win: &Win,
	keycode: u8,
	state: u16,
	down: bool,
	repeat: bool,
) {
	let arrow = x
		.input
		.core_keymap
		.borrow()
		.as_ref()
		.and_then(|map| map.arrow(keycode));
	with_core_state(shared, state, || {
		if let Some((key, sym)) = arrow {
			let code = keycodes::to_evdev(key.us_physical().0).expect("arrows have evdev codes");
			win.key_with_symbol(code, key, sym, down, repeat);
		} else if let Some(code) = u32::from(keycode).checked_sub(8) {
			win.key(code, down, repeat);
		}
	});
}

/// Dispatches with a core event's effective modifiers and layout without
/// changing the last keyboard state reported by XKB.
pub(super) fn with_core_state(shared: &Shared, state: u16, dispatch: impl FnOnce()) {
	let seat = &shared.seat;
	let (mods, group) = super::ime::core_split(state);
	let set = |mods: [u32; 3], groups: [u32; 3]| {
		if let Some(xkb) = seat.xkb.borrow().as_ref() {
			xkb.set_modifiers(mods, groups);
			seat.held.set(xkb.held());
		}
	};
	let latest = seat.xkb.borrow().as_ref().map(Keyboard::modifiers);
	if let Some((latest_mods, latest_groups)) = latest {
		set([mods, 0, 0], [group, 0, 0]);
		dispatch();
		set(latest_mods, latest_groups);
	} else {
		dispatch();
	}
}

/// A real key from the X server can arrive without the matching FocusIn
/// (pointer-root focus, or a keyboard grab ending). Repair the seat before
/// filtering it. Never infer focus from another client's XSendEvent.
fn restore_focus(shared: &Shared, win: &Win, window: Window) {
	if shared.seat.keyboard_focus.get() != Some(win.id) {
		focus(shared, window, NotifyDetail::NONLINEAR, true);
	}
}

/// Keyboard focus came to (`focused`) or left `window`; the focus moving
/// between its own subwindows (`detail` inferior) or following the pointer
/// within it does not count.
fn focus(shared: &Shared, window: Window, detail: NotifyDetail, focused: bool) {
	if matches!(detail, NotifyDetail::INFERIOR | NotifyDetail::POINTER) {
		return;
	}
	let Some(win) = Conn::window_of(shared, window) else {
		return;
	};
	let seat = &shared.seat;
	if focused {
		seat.keyboard_focus.set(Some(win.id));
	} else if seat.keyboard_focus.get() == Some(win.id) {
		seat.keyboard_focus.set(None);
	}
	if let Some(toplevel) = win.x11() {
		toplevel.set_active(&win, focused);
	}
	win.keyboard_focus(focused);
	win.sync_text_input();
}

/// The end of a pointer frame's scroll: to the page under the pointer when
/// it takes the wheel, else the app.
fn scroll(win: &Win, axes: Axes) {
	if win.webviews.pointing() {
		win.web_pointer_frame(axes);
	} else {
		win.pointer_frame(axes);
	}
}

/// A wheel scroll of `dx`, `dy` notches at server time `time`.
fn wheel(dx: f64, dy: f64, time: u32) -> Axes {
	Axes {
		dx: dx * 10.0,
		dy: dy * 10.0,
		steps: ((dx * 120.0).round() as i32, (dy * 120.0).round() as i32),
		wheel: true,
		any: true,
		time: Some(time),
		..Axes::default()
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn core_arrows_follow_server_keycodes() {
		let map = CoreKeymap {
			first: 96,
			width: 4,
			syms:  vec![
				keysyms::Right,
				0,
				keysyms::Right,
				0,
				keysyms::Left,
				keysyms::Left,
				0,
				0,
				keysyms::Down,
				0,
				0,
				0,
				keysyms::Up,
				0,
				keysyms::Up,
				0,
				keysyms::KP_Left,
				keysyms::KP_4,
				0,
				0,
				keysyms::Left,
				0,
				keysyms::a,
				keysyms::A,
			],
		};
		assert_eq!(map.arrow(96), Some((Key::Right, keysyms::Right)));
		assert_eq!(map.arrow(97), Some((Key::Left, keysyms::Left)));
		assert_eq!(map.arrow(98), Some((Key::Down, keysyms::Down)));
		assert_eq!(map.arrow(99), Some((Key::Up, keysyms::Up)));
		assert_eq!(map.arrow(100), None, "Num Lock still controls the keypad");
		assert_eq!(map.arrow(101), None, "a layout level can still type text");
		assert_eq!(map.arrow(95), None);
		assert_eq!(map.arrow(102), None);
	}

	#[test]
	fn only_the_matching_real_press_replaces_a_release_with_repeat() {
		let release = xproto::KeyReleaseEvent {
			response_type: xproto::KEY_RELEASE_EVENT,
			detail: 38,
			time: 100,
			event: 42,
			..Default::default()
		};
		let press = xproto::KeyPressEvent { response_type: xproto::KEY_PRESS_EVENT, ..release };
		assert!(repeats(&release, &press));
		assert!(!repeats(&release, &xproto::KeyPressEvent { time: 101, ..press }));
		assert!(!repeats(&release, &xproto::KeyPressEvent { detail: 39, ..press }));
		assert!(!repeats(&release, &xproto::KeyPressEvent { event: 43, ..press }));
		assert!(!repeats(&release, &xproto::KeyPressEvent {
			response_type: xproto::KEY_PRESS_EVENT | 0x80,
			..press
		}));
	}

	#[test]
	fn valuator_values_follow_their_mask_bits() {
		let one = Fp3232 { integral: 1, frac: 0 };
		let half = Fp3232 { integral: 2, frac: 1 << 31 };
		let set = valuators(&[0b1010, 1], &[one, half, one]);
		assert_eq!(set, [(1, 1.0), (3, 2.5), (32, 1.0)]);
		assert!(valuators(&[0b11], &[one]).len() == 1, "a short value list ends the set");
	}

	#[test]
	fn a_fraction_of_a_wheel_notch_carries_its_high_resolution_steps() {
		// A high-resolution wheel's valuator moves part of its increment.
		let axes = wheel(0.0, 0.25, 0);
		assert_eq!(axes.steps, (0, 30));
		assert!(axes.wheel);
		assert_eq!(wheel(-1.0, 0.0, 0).steps, (-120, 0));
	}

	#[cfg(feature = "global-input")]
	#[test]
	fn raw_wheel_buttons_scroll_a_line_with_the_dom_sign() {
		assert_eq!(global_scroll(4), Some(GlobalInput::Scroll { dx: 0.0, dy: -40.0 }));
		assert_eq!(global_scroll(5), Some(GlobalInput::Scroll { dx: 0.0, dy: 40.0 }));
		assert_eq!(global_scroll(6), Some(GlobalInput::Scroll { dx: -40.0, dy: 0.0 }));
		assert_eq!(global_scroll(7), Some(GlobalInput::Scroll { dx: 40.0, dy: 0.0 }));
		assert_eq!(global_scroll(1), None, "clicks are not scrolls");
	}

	#[test]
	fn scroll_deltas_count_from_the_last_value_in_notches() {
		let input = Input {
			version:     Some((2, 4)),
			core_keymap: RefCell::new(None),
			pointer:     2,
			devices:     RefCell::new(HashMap::new()),
		};
		input.devices.borrow_mut().insert(7, Scroller {
			axes:     vec![
				ScrollAxis { number: 2, horizontal: false, increment: 15.0, last: None },
				ScrollAxis { number: 3, horizontal: true, increment: -1.0, last: Some(4.0) },
			],
			touchpad: true,
		});
		assert_eq!(input.scrolled(7, &[(2, 30.0)]), Some((0.0, 0.0, true)), "unknown start");
		assert_eq!(input.scrolled(7, &[(2, 60.0), (3, 6.0)]), Some((-2.0, 2.0, true)));
		assert_eq!(input.scrolled(7, &[(0, 5.0)]), None, "plain motion scrolls nothing");
		assert_eq!(input.scrolled(9, &[(2, 1.0)]), None, "unknown device");
	}
}
