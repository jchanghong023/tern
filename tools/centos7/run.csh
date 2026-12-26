#!/bin/csh -f
# Execute, do not source: the launch environment belongs to Tern alone.
set launcher = "`/usr/bin/readlink -f -- "$0"`"
if ("$launcher" == "") then
    echo "Cannot locate the Tern launcher." > /dev/stderr
    exit 1
endif
exec /usr/bin/env TERN_CENTOS7_MODE=adaptive /bin/sh "$launcher:h/bin/launch.sh" $argv:q
