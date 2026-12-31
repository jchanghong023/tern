//! Traditional X11 keyboard maps. The server's keycodes are opaque: only
//! the symbols and modifier slots say what a key does. Keep the wire index
//! for lookup and repeats; translate to a PC position only for consumers
//! that need one (shortcuts and embedded pages).

use std::cell::Cell;

use stencil_input::Held;
use x11rb::{
	connection::Connection as _, protocol::xproto::ConnectionExt as _, xcb_ffi::XCBConnection,
};
use xkbcommon_dl::keysyms as k;

use super::{Code, EVDEV_OFFSET, keycodes, named};

const SHIFT: u32 = 1;
const LOCK: u32 = 2;
const CTRL: u32 = 4;
const MOD1: u32 = 8;
const MOD2: u32 = 16;
const MOD4: u32 = 64;

/// Legacy X11 Cyrillic and Greek blocks (keysymdef.h), not Unicode
/// codepoints. Keep text input working even without libxkbcommon.
pub(super) fn legacy_char(sym: u32) -> Option<char> {
	let (start, text) = match sym {
		0x6a1..=0x6bf => (0x6a1, "ђѓёєѕіїјљњћќґўџ№ЂЃЁЄЅІЇЈЉЊЋЌҐЎЏ"),
		0x6c0..=0x6df => (0x6c0, "юабцдефгхийклмнопярстужвьызшэщчъ"),
		0x6e0..=0x6ff => (0x6e0, "ЮАБЦДЕФГХИЙКЛМНОПЯРСТУЖВЬЫЗШЭЩЧЪ"),
		0x7a1..=0x7bb => (0x7a1, "ΆΈΉΊΪ\0ΌΎΫ\0Ώ\0\0΅―\0άέήίϊΐόύϋΰώ"),
		0x7c1..=0x7d9 => (0x7c1, "ΑΒΓΔΕΖΗΘΙΚΛΜΝΞΟΠΡΣ\0ΤΥΦΧΨΩ"),
		0x7e1..=0x7f9 => (0x7e1, "αβγδεζηθικλμνξοπρσςτυφχψω"),
		_ => return None,
	};
	text
		.chars()
		.nth((sym - start) as usize)
		.filter(|&ch| ch != '\0')
}

/// The two shift levels of a key in the current group.
#[derive(Clone, Copy)]
pub(super) struct Levels {
	pub base:    u32,
	pub shifted: u32,
}

impl Levels {
	/// A missing second symbol means the case pair for a letter or a
	/// one-level key otherwise (X11 protocol, Keyboard Encoding).
	fn new(base: u32, shifted: u32) -> Self {
		if shifted != k::NoSymbol {
			return Self { base, shifted };
		}
		Self::case_pair(base)
	}

	fn case_pair(sym: u32) -> Self {
		let (base, shifted) = match sym {
			k::A..=k::Z | 0xc0..=0xd6 | 0xd8..=0xde | 0x7c1..=0x7d2 | 0x7d4..=0x7d9 => (sym + 32, sym),
			k::a..=k::z | 0xe0..=0xf6 | 0xf8..=0xfe | 0x7e1..=0x7f2 | 0x7f4..=0x7f9 => (sym, sym - 32),
			0x7f3 => (sym, k::Greek_SIGMA),
			0x7a1..=0x7a5 | 0x7a7..=0x7a9 | 0x7ab => (sym + 16, sym),
			0x7b1..=0x7b5 | 0x7b7..=0x7b9 | 0x7bb => (sym, sym - 16),
			0x6a1..=0x6af => (sym, sym + 16),
			0x6b1..=0x6bf => (sym - 16, sym),
			0x6c0..=0x6df => (sym, sym + 32),
			0x6e0..=0x6ff => (sym - 32, sym),
			0x0100_0100..=0x0110_ffff => {
				let Some(ch) = char::from_u32(sym - 0x0100_0000) else {
					return Self { base: sym, shifted: sym };
				};
				let mut lower = ch.to_lowercase();
				let mut upper = ch.to_uppercase();
				match (lower.next(), lower.next(), upper.next(), upper.next()) {
					(Some(lo), None, Some(hi), None) => {
						(0x0100_0000 | u32::from(lo), 0x0100_0000 | u32::from(hi))
					},
					_ => (sym, sym),
				}
			},
			_ => (sym, sym),
		};
		Self { base, shifted }
	}

	fn select(self, mods: u32, masks: &Masks) -> u32 {
		let mut shift = mods & (SHIFT | masks.shift_lock) != 0;
		if (k::KP_Space..=k::KP_Equal).contains(&self.shifted) {
			shift ^= mods & masks.num != 0;
		} else if mods & LOCK != 0 && masks.shift_lock == 0 && self.base != self.shifted {
			shift ^= Self::case_pair(self.base).shifted == self.shifted;
		}
		if shift { self.shifted } else { self.base }
	}

	/// Resolve the unshifted position, not a shifted digit or the navigation
	/// action sharing a keypad key. Modifier roles are swapped by the host.
	pub fn physical(self) -> Option<u32> {
		let code = match self.base {
			k::Control_L => Code::ControlLeft,
			k::Control_R => Code::ControlRight,
			k::Shift_L => Code::ShiftLeft,
			k::Shift_R => Code::ShiftRight,
			k::Alt_L | k::Meta_L => Code::AltLeft,
			k::Alt_R | k::Meta_R | k::ISO_Level3_Shift | k::Mode_switch => Code::AltRight,
			k::Super_L => Code::MetaLeft,
			k::Super_R => Code::MetaRight,
			k::Caps_Lock | k::Shift_Lock => Code::CapsLock,
			k::Num_Lock => Code::NumLock,
			k::Menu => Code::ContextMenu,
			k::KP_Insert | k::KP_0 => Code::Numpad0,
			k::KP_End | k::KP_1 => Code::Numpad1,
			k::KP_Down | k::KP_2 => Code::Numpad2,
			k::KP_Next | k::KP_3 => Code::Numpad3,
			k::KP_Left | k::KP_4 => Code::Numpad4,
			k::KP_Begin | k::KP_5 => Code::Numpad5,
			k::KP_Right | k::KP_6 => Code::Numpad6,
			k::KP_Home | k::KP_7 => Code::Numpad7,
			k::KP_Up | k::KP_8 => Code::Numpad8,
			k::KP_Prior | k::KP_9 => Code::Numpad9,
			k::KP_Delete | k::KP_Decimal => Code::NumpadDecimal,
			k::KP_Enter => Code::NumpadEnter,
			k::KP_Divide => Code::NumpadDivide,
			k::KP_Multiply => Code::NumpadMultiply,
			k::KP_Subtract => Code::NumpadSubtract,
			k::KP_Add => Code::NumpadAdd,
			k::KP_Equal => Code::NumpadEqual,
			k::KP_Separator => Code::NumpadComma,
			k::F1..=k::F20 => Code::function_key(u8::try_from(self.base - k::F1 + 1).ok()?)?,
			0x21..=0x7e => Code::us_key(char::from_u32(self.base)?)?.0,
			_ => named(self.base)?.us_physical().0,
		};
		keycodes::to_evdev(code)
	}
}

/// Mod1 through Mod5 have no fixed roles on a core server.
#[derive(Default)]
struct Masks {
	alt:        u32,
	super_key:  u32,
	num:        u32,
	mode:       u32,
	level3:     u32,
	shift_lock: u32,
}

pub(super) struct CoreKeymap {
	first: u8,
	width: usize,
	syms:  Vec<u32>,
	masks: Masks,
	state: Cell<([u32; 3], [u32; 3])>,
}

impl CoreKeymap {
	pub fn read(xcb: &XCBConnection) -> Option<Self> {
		let setup = xcb.setup();
		let first = setup.min_keycode;
		let keys = xcb
			.get_keyboard_mapping(first, setup.max_keycode - first + 1)
			.ok()?;
		let modifiers = xcb.get_modifier_mapping().ok();
		let reply = keys.reply().ok()?;
		let modifiers = modifiers.and_then(|cookie| cookie.reply().ok());
		Some(Self::new(
			first,
			reply.keysyms_per_keycode.into(),
			reply.keysyms,
			modifiers.as_ref().map_or(&[], |m| m.keycodes.as_slice()),
		))
	}

	fn new(first: u8, width: usize, syms: Vec<u32>, modifiers: &[u8]) -> Self {
		let mut masks = Masks::default();
		let per_slot = modifiers.len() / 8;
		let mut map = Self { first, width, syms, masks: Masks::default(), state: Cell::default() };
		if per_slot == 0 {
			masks = Masks { alt: MOD1, num: MOD2, super_key: MOD4, ..Masks::default() };
		} else {
			for (slot, codes) in modifiers.chunks_exact(per_slot).enumerate() {
				let bit = 1 << slot;
				for &code in codes {
					let Some(row) = map.row(u32::from(code)) else {
						continue;
					};
					match row.first().copied() {
						Some(k::Alt_L | k::Alt_R | k::Meta_L | k::Meta_R) => masks.alt |= bit,
						Some(k::Super_L | k::Super_R) => masks.super_key |= bit,
						Some(k::Num_Lock) => masks.num |= bit,
						Some(k::Mode_switch) => masks.mode |= bit,
						Some(k::ISO_Level3_Shift) => masks.level3 |= bit,
						Some(k::Shift_Lock) => masks.shift_lock |= bit,
						_ => {},
					}
				}
			}
		}
		map.masks = masks;
		map
	}

	fn row(&self, keycode: u32) -> Option<&[u32]> {
		let index = usize::from(u8::try_from(keycode).ok()?.checked_sub(self.first)?);
		let start = index * self.width;
		self.syms.get(start..start + self.width)
	}

	pub fn set_modifiers(&self, mods: [u32; 3], groups: [u32; 3]) {
		self.state.set((mods, groups));
	}

	pub const fn modifiers(&self) -> ([u32; 3], [u32; 3]) {
		self.state.get()
	}

	fn effective(&self) -> u32 {
		let ([a, b, c], _) = self.state.get();
		a | b | c
	}

	pub fn held(&self) -> Held {
		let mods = self.effective();
		Held {
			shift: mods & SHIFT != 0,
			ctrl:  mods & CTRL != 0,
			alt:   mods & self.masks.alt != 0,
			meta:  mods & self.masks.super_key != 0,
		}
	}

	pub fn levels(&self, code: u32) -> Option<Levels> {
		self.pair(code, false)
	}

	fn pair(&self, code: u32, apply_level3: bool) -> Option<Levels> {
		let row = self.row(code.checked_add(EVDEV_OFFSET)?)?;
		let (_, [base, latched, locked]) = self.state.get();
		let mods = self.effective();
		let level3 = mods & self.masks.level3 != 0;
		let group = if !level3 && mods & self.masks.mode != 0 {
			1
		} else {
			base.wrapping_add(latched).wrapping_add(locked) & 3
		};
		let at = |offset: usize| {
			row.get(offset..)
				.filter(|r| r.first().is_some_and(|&s| s != k::NoSymbol))
		};
		// XKB §12.4 puts the first two levels of both groups first,
		// then the extra levels. Traditional four-column maps instead
		// use the second pair directly. Mod5 can contain both switches.
		let mut pair = at(group as usize * 2).unwrap_or(row);
		if apply_level3 && level3 {
			pair = (if group == 1 { at(6) } else { None })
				.or_else(|| at(4))
				.or_else(|| at(2))
				.unwrap_or(pair);
		}
		let &base = pair.first().filter(|&&s| s != k::NoSymbol)?;
		Some(Levels::new(base, pair.get(1).copied().unwrap_or(k::NoSymbol)))
	}

	pub fn sym(&self, code: u32) -> Option<u32> {
		Some(self.pair(code, true)?.select(self.effective(), &self.masks))
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::linux::keyboard::{Key, Keyboard, Map, StateFrom, Typed, us, virtual_key};

	// The first wire key deliberately lands on the US Escape position.
	fn keyboard<const N: usize>(rows: &[[u32; N]], modifiers: &[u8]) -> Keyboard {
		Keyboard {
			map:   Map::Us(us::Us::default()),
			state: StateFrom::Core,
			core:  Some(Box::new(CoreKeymap::new(9, N, rows.as_flattened().to_vec(), modifiers))),
		}
	}

	#[test]
	fn drag_escape_follows_the_wire_mapping_and_active_level() {
		let kb = keyboard(&[[k::Right, 0], [k::Escape, k::Home]], &[]);
		assert!(!kb.is_core_escape(9));
		assert!(kb.is_core_escape(10));
		kb.set_modifiers([SHIFT, 0, 0], [0; 3]);
		assert!(!kb.is_core_escape(10));
	}

	#[test]
	fn caps_lock_inverts_explicit_and_inferred_legacy_case_pairs() {
		let mut kb = keyboard(
			&[
				[k::Greek_alpha, k::Greek_ALPHA],
				[k::Cyrillic_a, k::Cyrillic_A],
				[k::Greek_ALPHA, 0],
				[k::Cyrillic_a, 0],
			],
			&[],
		);
		for (mods, greek, cyrillic) in
			[(0, "α", "а"), (SHIFT, "Α", "А"), (LOCK, "Α", "А"), (SHIFT | LOCK, "α", "а")]
		{
			kb.set_modifiers([mods, 0, 0], [0; 3]);
			for (code, expected) in (1..).zip([greek, cyrillic, greek, cyrillic]) {
				assert_eq!(kb.typed(code), Typed::Text(expected.into()));
			}
		}
	}

	#[test]
	fn altgr_uses_extra_levels_without_changing_the_physical_key() {
		let mut kb = keyboard(
			&[
				[k::q, k::Q, k::q, k::Q, k::at, k::numbersign],
				[k::ISO_Level3_Shift, 0, 0, 0, 0, 0],
				[k::Mode_switch, 0, 0, 0, 0, 0],
				[k::q, k::Q, k::a, k::A, k::at, 0],
			],
			&[0, 0, 0, 0, 0, 0, 11, 10],
		);
		kb.set_modifiers([128, 0, 0], [0; 3]);
		assert_eq!(kb.typed(1), Typed::Text("@".into()));
		assert_eq!(kb.unshifted(1), Some('q'));
		assert_eq!(virtual_key(kb.physical(1)), Code::KeyQ);
		kb.set_modifiers([128 | SHIFT, 0, 0], [0; 3]);
		assert_eq!(kb.typed(1), Typed::Text("#".into()));
		kb.set_modifiers([MOD4, 0, 0], [0; 3]);
		assert_eq!(kb.typed(4), Typed::Text("a".into()));

		let mut short = keyboard(&[[k::q, k::Q, k::at, 0], [k::ISO_Level3_Shift, 0, 0, 0]], &[
			0, 0, 0, 0, 0, 0, 0, 10,
		]);
		short.set_modifiers([128, 0, 0], [0; 3]);
		assert_eq!(short.typed(1), Typed::Text("@".into()));
	}

	#[test]
	fn core_navigation_follows_server_keycodes() {
		let keys = [
			(k::Right, Key::Right, 106),
			(k::Left, Key::Left, 105),
			(k::Down, Key::Down, 108),
			(k::Up, Key::Up, 103),
			(k::Home, Key::Home, 102),
			(k::End, Key::End, 107),
			(k::Prior, Key::PageUp, 104),
			(k::Next, Key::PageDown, 109),
			(k::Insert, Key::Other(Code::Insert), 110),
			(k::Delete, Key::Delete, 111),
			(k::BackSpace, Key::Backspace, 14),
			(k::Escape, Key::Escape, 1),
			(k::Return, Key::Enter, 28),
			(k::Tab, Key::Tab, 15),
		];
		let mut kb = keyboard(&keys.map(|(sym, ..)| [sym, 0, sym, 0]), &[]);
		for (index, (sym, key, evdev)) in (1..).zip(keys) {
			assert_eq!(kb.sym(index), sym);
			assert_eq!(kb.key(index, kb.held()), key);
			assert_eq!(kb.physical(index), evdev);
			assert_eq!(kb.typed(index), Typed::Nothing);
		}
	}

	#[test]
	fn function_keys_and_backtab_use_the_active_level() {
		let mut rows: Vec<_> = (k::F1..=k::F12).map(|sym| [sym, 0, 0, 0]).collect();
		rows.push([k::Tab, k::ISO_Left_Tab, 0, 0]);
		rows[0][1] = k::F2;
		let kb = keyboard(&rows, &[]);
		for n in 1..=12u8 {
			let code = u32::from(n);
			assert_eq!(kb.key(code, kb.held()), Key::F(n));
			assert_eq!(virtual_key(kb.physical(code)), Code::function_key(n).unwrap());
		}
		kb.set_modifiers([SHIFT, 0, 0], [0; 3]);
		assert_eq!(kb.key(1, kb.held()), Key::F(2));
		assert_eq!(virtual_key(kb.physical(1)), Code::F1);
		assert_eq!(kb.sym(13), k::ISO_Left_Tab);
		assert_eq!(kb.key(13, kb.held()), Key::Tab);
		assert!(kb.held().shift);
	}

	#[test]
	fn modifier_slots_and_keypad_follow_the_server() {
		let rows = [
			[k::Control_L, 0, 0, 0],
			[k::Control_R, 0, 0, 0],
			[k::Alt_L, 0, 0, 0],
			[k::Alt_R, 0, 0, 0],
			[k::Num_Lock, 0, 0, 0],
			[k::Super_L, 0, 0, 0],
			[k::KP_Home, k::KP_7, 0, 0],
			[k::KP_Insert, k::KP_0, 0, 0],
		];
		// Mod1 is Num Lock, Mod2 is Super, Mod4 is Alt.
		let mut kb = keyboard(&rows, &[0, 0, 9, 13, 14, 0, 11, 0]);
		for (code, role) in
			(1..).zip([Code::MetaLeft, Code::MetaRight, Code::AltLeft, Code::AltRight])
		{
			assert_eq!(kb.key(code, kb.held()), Key::Other(role));
			assert!(!kb.repeats(kb.physical(code)));
		}
		kb.set_modifiers([CTRL | MOD4, 0, 0], [0; 3]);
		assert_eq!(kb.held(), Held { ctrl: true, alt: true, ..Held::default() });
		assert_eq!(kb.key(7, kb.held()), Key::Home);
		assert_eq!(kb.key(8, kb.held()), Key::Other(Code::Insert));
		kb.set_modifiers([MOD1, 0, 0], [0; 3]);
		assert_eq!(kb.held(), Held::default());
		assert_eq!(kb.typed(7), Typed::Text("7".into()));
		assert_eq!(kb.key(8, kb.held()), Key::Char('0'));
		assert_eq!(virtual_key(kb.physical(7)), Code::Numpad7);
		kb.set_modifiers([MOD1 | SHIFT, 0, 0], [0; 3]);
		assert_eq!(kb.key(7, kb.held()), Key::Home);
		assert_eq!(kb.typed(7), Typed::Nothing);
	}

	#[test]
	fn text_layouts_locks_and_missing_rows_do_not_use_stale_positions() {
		let mut kb = keyboard(
			&[[k::Home, k::End, k::a, k::A], [k::z, 0, 0, 0], [k::Mode_switch, 0, 0, 0], [0; 4]],
			&[0, 0, 0, 0, 0, 0, 0, 11],
		);
		assert_eq!(kb.key(1, kb.held()), Key::Home);
		kb.set_modifiers([SHIFT, 0, 0], [0; 3]);
		assert_eq!(kb.key(1, kb.held()), Key::End);
		assert_eq!(kb.typed(2), Typed::Text("Z".into()));
		kb.set_modifiers([0, 0, LOCK], [1, 0, 0]);
		assert_eq!(kb.unshifted(1), Some('a'));
		assert_eq!(kb.typed(1), Typed::Text("A".into()));
		kb.set_modifiers([128, 0, 0], [0; 3]);
		assert_eq!(kb.typed(1), Typed::Text("a".into()));
		assert_eq!(kb.code_of('a'), Some(1));
		assert_eq!(kb.typed(4), Typed::Text("3".into()), "empty row falls back");
		assert_eq!(kb.typed(5), Typed::Text("4".into()), "past the map");
		kb.set_modifiers([0; 3], [0; 3]);
		assert_eq!(kb.key(1, kb.held()), Key::Home);
	}
}
