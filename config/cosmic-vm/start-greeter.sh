#!/bin/sh
export LANG=en_US.UTF-8
export DBUS_SYSTEM_BUS_ADDRESS=unix:path=/run/dbus/system_bus_socket
export XDG_RUNTIME_DIR=/run/cosmic-greeter
export LIBSEAT_BACKEND=seatd
export LP_NUM_THREADS=1
export RAYON_NUM_THREADS=1
export ICED_BACKEND=tiny-skia
exec /usr/bin/dbus-run-session -- /usr/bin/cosmic-comp /usr/bin/cosmic-greeter
