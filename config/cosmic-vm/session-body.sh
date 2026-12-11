#!/bin/sh
set -eu
export LANG=en_US.UTF-8
if [ -x /usr/bin/hatos-verify-cosmic-editor ]; then
    : > /home/cosmic/hatos-cosmic-proof.txt
    /usr/bin/hatos-verify-cosmic-editor &
    /usr/bin/hatos-verify-cosmic-editor --open </dev/null &
fi
exec /usr/bin/cosmic-session
