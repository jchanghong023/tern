#!/bin/sh
# Embedded as tern --diagnose. No report file, terminal input, or raw command output.
exec </dev/null
export LC_ALL=C

printf 'Tern performance diagnostic\n\nHost (system-wide)\n'
cpus=$(/usr/bin/getconf _NPROCESSORS_ONLN 2>/dev/null)
case "$cpus" in
    ''|*[!0-9]*) printf 'Online logical CPUs: unavailable\n' ;;
    *) printf 'Online logical CPUs: %s\n' "$cpus" ;;
esac

/usr/bin/awk '
function sample(values,   line, fields, i) {
    if ((getline line < "/proc/stat") != 1) return 0
    close("/proc/stat")
    if (split(line, fields) < 9 || fields[1] != "cpu") return 0
    for (i = 2; i <= 9; i++) values[i] = fields[i]
    return 1
}
BEGIN {
    if (!sample(before) || system("/usr/bin/sleep 1") || !sample(after)) exit 1
    for (i = 2; i <= 9; i++) {
        delta[i] = after[i] - before[i]
        if (delta[i] < 0) exit 1
        total += delta[i]
    }
    if (!total) exit 1
    busy = total - delta[5] - delta[6] - delta[9]
    printf "CPU (1 s): %.1f%% busy, %.1f%% I/O wait, %.1f%% steal\n", \
        100 * busy / total, 100 * delta[6] / total, 100 * delta[9] / total
}' 2>/dev/null || printf 'CPU activity: unavailable\n'

/usr/bin/awk '
$1 == "MemTotal:" || $1 == "MemAvailable:" || $1 == "SwapTotal:" || $1 == "SwapFree:" {
    value[$1] = $2
}
function metric(key, label) {
    if (key in value) printf "%s: %.0f MiB\n", label, value[key] / 1024
    else print label ": unavailable"
}
END {
    metric("MemTotal:", "RAM total")
    metric("MemAvailable:", "RAM available")
    metric("SwapTotal:", "Swap total")
    metric("SwapFree:", "Swap free")
}
' /proc/meminfo 2>/dev/null || printf 'Memory and swap: unavailable\n'

# Use an isolated, noninteractive shell. Only fixed labels and a validated
# version leave the filter; never inspect the user's bindings or history.
printf '\ntcsh (clean shell, no startup files)\n'
tcsh=/bin/tcsh
[ -x "$tcsh" ] || tcsh=$(command -v tcsh 2>/dev/null)
if [ ! -x "$tcsh" ] || [ ! -x /usr/bin/timeout ] || [ ! -x /usr/bin/env ] || [ ! -x /usr/bin/awk ]; then
    printf 'Unavailable: tcsh or a required probe tool was not found.\n'
else
    /usr/bin/timeout -k 1 3 /usr/bin/env -i HOME=/dev/null PATH=/usr/bin:/bin \
        LC_ALL=C TERM=xterm-256color "$tcsh" -f -c '
        echo $tcsh
        history -h 1 && echo history-ok
        while ($#argv)
            bindkey "$argv[1]" "$argv[2]"
            bindkey "$argv[1]"
            echo expected $argv[2]
            shift
            shift
        end
        echo done
    ' '^[[H' beginning-of-line '^[[F' end-of-line \
      '^[OH' beginning-of-line '^[OF' end-of-line \
      '^[[1;5D' backward-word '^[[1;5C' forward-word \
      '^H' backward-delete-word '^?' backward-delete-char \
      '^[[Z' complete-word-back \
      '^[[3~' delete-char '^[[3;5~' delete-word \
      '^[[A' history-search-backward '^[[B' history-search-forward \
      '^R' i-search-back 2>/dev/null | /usr/bin/awk '
        NR == 1 && /^[0-9]+\.[0-9]+(\.[0-9]+)?$/ { version = $0 }
        $0 == "history-ok" { history = 1 }
        $2 == "->" { actual = $3 }
        $1 == "expected" {
            if (actual != $2) {
                if ($2 ~ /history|search/) search_failed = 1
                else editing_failed = 1
            }
            actual = ""
        }
        $0 == "done" { done = 1 }
        END {
            if (!version) { print "tcsh: unavailable (missing, failed or timed out)"; exit }
            print "tcsh version: " version
            print "History builtin (-h): " (history ? "ok" : "unavailable")
            print "Editing bindings (Home/End, word motion, deletion, Shift+Tab): " \
                (done && !editing_failed ? "ok" : "unavailable")
            print "History search bindings (Up/Down, Ctrl+R): " \
                (done && !search_failed ? "ok" : "unavailable")
        }'
fi

printf '\nConfigured X11 display\n'
if [ "${DISPLAY:+set}" != set ]; then
    printf 'Unavailable: DISPLAY is not set.\n'
    exit 0
fi
if [ ! -x /usr/bin/timeout ]; then
    printf 'Unavailable: timeout is not installed.\n'
    exit 0
fi
for python in /usr/bin/python3 /usr/libexec/platform-python /usr/bin/python; do
    [ -x "$python" ] && break
    python=
done
if [ -z "$python" ]; then
    printf 'Unavailable: system Python was not found.\n'
    exit 0
fi

# Query server capabilities and keymap definitions, not windows, key state
# or events. Suppress Xlib errors because they can contain the display name.
/usr/bin/timeout -k 1 5 "$python" -E -S - 2>/dev/null <<'PY'
from ctypes import (CDLL, Structure, POINTER, byref, c_int, c_long, c_short,
                    c_ubyte, c_ulong, c_void_p, c_char_p)
import sys


def bind(library, name, result, *args):
    function = getattr(library, name)
    function.restype = result
    function.argtypes = args
    return function


x11 = CDLL('libX11.so.6')
display = bind(x11, 'XOpenDisplay', c_void_p, c_char_p)(None)
if not display:
    sys.exit(2)

screen = bind(x11, 'XDefaultScreen', c_int, c_void_p)(display)
width = bind(x11, 'XDisplayWidth', c_int, c_void_p, c_int)(display, screen)
height = bind(x11, 'XDisplayHeight', c_int, c_void_p, c_int)(display, screen)
depth = bind(x11, 'XDefaultDepth', c_int, c_void_p, c_int)(display, screen)
max_request = (bind(x11, 'XExtendedMaxRequestSize', c_long, c_void_p)(display)
               or bind(x11, 'XMaxRequestSize', c_long, c_void_p)(display))

query = bind(x11, 'XQueryExtension', c_int, c_void_p, c_char_p,
             POINTER(c_int), POINTER(c_int), POINTER(c_int))
opcode, event, error = c_int(), c_int(), c_int()


def extension(name):
    return query(display, name, byref(opcode), byref(event), byref(error))


capabilities = [(name, extension(wire_name)) for name, wire_name in (
    ('Present', b'Present'), ('XInput extension', b'XInputExtension'), ('MIT-SHM', b'MIT-SHM'))]


class Timespec(Structure):
    _fields_ = [('sec', c_long), ('nsec', c_long)]


clock = bind(CDLL(None), 'clock_gettime', c_int, c_int, POINTER(Timespec))
stamp = Timespec()


def monotonic_ns():
    if clock(1, byref(stamp)) != 0:  # Linux CLOCK_MONOTONIC
        raise OSError('monotonic clock unavailable')
    return stamp.sec * 1000000000 + stamp.nsec


rtt = []
for _ in range(5):
    start = monotonic_ns()
    extension(b'Present')  # A small request/reply even when Present is absent.
    rtt.append((monotonic_ns() - start) / 1000000.0)

print('Default screen: {} x {} px, depth {}'.format(width, height, depth))
print('Maximum X11 request: {} bytes'.format(max_request * 4))
for name, available in capabilities:
    print('{}: {}'.format(name, 'advertised' if available else 'not advertised'))
print('X11 request round trip (median of 5): {:.2f} ms'.format(sorted(rtt)[2]))
sys.stdout.flush()


class ExtensionVersion(Structure):
    _fields_ = [('present', c_int), ('major', c_short), ('minor', c_short)]


def input_mode():
    if not extension(b'XInputExtension'):
        print('XInput version: absent')
        return 'core X11'
    # The original GetExtensionVersion request also works on XI 1.x, where
    # sending XIQueryVersion directly can cause a fatal Xlib BadRequest.
    try:
        xi = CDLL('libXi.so.6')
        get_version = bind(xi, 'XGetExtensionVersion', c_void_p, c_void_p, c_char_p)
        ptr = get_version(display, b'XInputExtension')
        if ptr and ptr != 1:  # NoSuchExtension
            version = ExtensionVersion.from_address(ptr)
            if version.present:
                print('XInput version: {}.{}'.format(version.major, version.minor))
                return 'XI2' if (version.major, version.minor) >= (2, 2) else 'core X11'
    except (OSError, AttributeError):
        pass
    print('XInput version: unavailable')
    return None


def xkb_usable():
    if not extension(b'XKEYBOARD'):
        print('XKB: absent')
        return False
    major, minor = c_int(1), c_int(0)
    try:
        setup = bind(x11, 'XkbQueryExtension', c_int, c_void_p, *([POINTER(c_int)] * 5))
    except AttributeError:
        print('XKB: probe unavailable')
        return None
    usable = setup(display, byref(opcode), byref(event), byref(error),
                   byref(major), byref(minor))
    if usable:
        print('XKB: usable (protocol {}.{})'.format(major.value, minor.value))
    else:
        print('XKB: advertised but unusable (version negotiation failed)')
    return bool(usable)


def check_mapping():
    low, high, columns = c_int(), c_int(), c_int()
    bind(x11, 'XDisplayKeycodes', c_int, c_void_p, POINTER(c_int), POINTER(c_int))(
        display, byref(low), byref(high))
    count = high.value - low.value + 1
    mapping = bind(x11, 'XGetKeyboardMapping', POINTER(c_ulong), c_void_p,
                   c_ubyte, c_int, POINTER(c_int))(display, low.value, count, byref(columns))
    if not mapping or columns.value <= 0:
        print('Core key mapping: unavailable')
        return
    symbols = set(mapping[i] for i in range(count * columns.value))
    symbols.discard(0)  # NoSymbol also denotes an unknown keysym name.
    keysym = bind(x11, 'XStringToKeysym', c_ulong, c_char_p)
    print('Core key mapping (symbol presence only, any level):')
    for label, names in (
            ('Arrows', 'Left Right Up Down'),
            ('Home/End, Page Up/Down, Insert/Delete, Return', 'Home End Prior Next Insert Delete Return'),
            ('Tab/BackTab, Escape, Backspace', 'Tab ISO_Left_Tab Escape BackSpace'),
            ('F1-F12', ' '.join('F{}'.format(i) for i in range(1, 13))),
            ('Modifiers', 'Shift_L Shift_R Control_L Control_R Alt_L Alt_R Super_L Super_R Caps_Lock Num_Lock'),
            ('Keypad navigation', 'KP_Left KP_Right KP_Up KP_Down KP_Home KP_End KP_Prior KP_Next KP_Insert KP_Delete KP_Begin'),
            ('Keypad digits', ' '.join('KP_{}'.format(i) for i in range(10))),
            ('Keypad operators', 'KP_Enter KP_Add KP_Subtract KP_Multiply KP_Divide KP_Decimal')):
        missing = [name for name in names.split() if keysym(name.encode('ascii')) not in symbols]
        print('  {}: {}'.format(label, 'missing ' + ', '.join(missing) if missing else 'ok'))


mode = input_mode()
xkb = xkb_usable()
if xkb:
    keyboard = 'server XKB (requires working client libraries and keymap)'
elif xkb is None or mode is None:
    keyboard = 'unknown'
elif mode == 'core X11':
    keyboard = 'legacy server core keymap preferred'
else:
    keyboard = 'local layout fallback'
print('CentOS 7 keyboard mode (inferred): {}; {}'.format(mode or 'unknown input', keyboard))
sys.stdout.flush()
check_mapping()
PY
case $? in
    0) ;;
    2) printf 'Unavailable: cannot open the configured display.\n' ;;
    124|137) printf 'Unavailable: X11 probe timed out.\n' ;;
    *) printf 'Unavailable: system Python, Xlib, or the X11 query failed.\n' ;;
esac
