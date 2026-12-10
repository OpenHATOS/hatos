#!/bin/sh
set -eu
if [ -x /usr/bin/hatos-verify-cosmic-editor ]; then
    : > /home/cosmic/hatos-cosmic-proof.txt
    /usr/bin/hatos-verify-cosmic-editor &
    /usr/bin/hatos-verify-cosmic-editor --open </dev/null &
fi
exec /usr/bin/cosmic-session
