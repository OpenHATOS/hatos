#!/bin/sh
export DBUS_SYSTEM_BUS_ADDRESS=unix:path=/run/dbus/system_bus_socket
export HOME=/home/cosmic
export XDG_DATA_HOME=/home/cosmic/.local/share
export XDG_CONFIG_HOME=/home/cosmic/.config
export XDG_CACHE_HOME=/home/cosmic/.cache
export XDG_STATE_HOME=/home/cosmic/.local/state
export XDG_RUNTIME_DIR=/run/user/1001
export XDG_CURRENT_DESKTOP=COSMIC
export XDG_SESSION_DESKTOP=COSMIC
export XDG_SESSION_TYPE=wayland
export XDG_SESSION_ID=hatos
export LIBSEAT_BACKEND=seatd
export LP_NUM_THREADS=1
export RAYON_NUM_THREADS=1
export ICED_BACKEND=tiny-skia
export LIBGL_ALWAYS_SOFTWARE=1
# Hat Rack publishes each installed package's desktop entry under <store>/share/applications
# (crates/hatos-rack/src/store.rs). The launcher reads the entries from XDG_DATA_DIRS, so the
# store's share directory goes first. The store path is the one main.rs uses (STORE).
export XDG_DATA_DIRS=/var/lib/hatos/rack/share:/usr/local/share:/usr/share
uid=$(/bin/busybox id -u)
if [ "$uid" != 1001 ]; then
    printf 'HATOS COSMIC session proof received unexpected UID %s\n' "$uid" >&2
    exit 1
fi
if [ -f /.cargo/config.toml ]; then
    export PATH="/home/cosmic/.cargo/bin:$PATH"
fi
printf 'HATOS COSMIC authenticated session uid=%s\n' "$uid" >&2
exec /usr/bin/dbus-run-session -- /bin/sh /usr/bin/hatos-cosmic-session-body
