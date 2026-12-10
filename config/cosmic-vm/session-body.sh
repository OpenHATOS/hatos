#!/bin/sh
set -eu
: > /home/cosmic/hatos-cosmic-proof.txt
/usr/bin/hatos-verify-cosmic-editor &
/usr/bin/hatos-verify-cosmic-editor --open </dev/null &
exec /usr/bin/cosmic-session
