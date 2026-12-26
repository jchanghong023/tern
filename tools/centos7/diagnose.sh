#!/bin/sh
# Called by diagnose.csh. No report file, terminal input, or raw command output.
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

# Use only the configured display connection. Query no windows, input, or
# properties. Suppress Xlib errors because they can contain the display name.
/usr/bin/timeout -k 1 5 "$python" -E -S - 2>/dev/null <<'PY'
from ctypes import CDLL, Structure, POINTER, byref, c_int, c_long, c_void_p, c_char_p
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
PY
case $? in
    0) ;;
    2) printf 'Unavailable: cannot open the configured display.\n' ;;
    124|137) printf 'Unavailable: X11 probe timed out.\n' ;;
    *) printf 'Unavailable: system Python, Xlib, or the X11 query failed.\n' ;;
esac
