#!/bin/sh
exec /usr/bin/dbus-send --system --print-reply --dest=org.freedesktop.login1 \
    /org/freedesktop/login1/session/auto org.freedesktop.login1.Session.Lock
