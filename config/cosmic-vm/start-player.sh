#!/bin/sh
# Player needs Iced's shader renderer. Keep this choice local to Player.
export ICED_BACKEND=wgpu
export WGPU_BACKEND=gl
export GST_REGISTRY_FORK=no
exec /usr/bin/cosmic-player "$@"
