#!/bin/csh -f
# Execute, do not source. The diagnostic does not use terminal input.
set launcher = "`/usr/bin/readlink -f -- "$0"`"
if ("$launcher" == "" || ! -r "$launcher:h/diagnose.sh") then
    echo "Cannot locate the Tern diagnostic." > /dev/stderr
    exit 1
endif
exec /bin/sh "$launcher:h/diagnose.sh" < /dev/null
