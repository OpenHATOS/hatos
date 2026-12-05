if [[ ${HATOS_EXTRA_CMDLINE:-} =~ (^|[[:space:]])hatos\.(disposable_vm|ext4\.defer_checkpoint)(=|[[:space:]]|$) ]]; then
    echo "Checkpoint and disposable VM flags belong on disposable QEMU command lines" >&2
    exit 1
fi

# Reuse the exclusive lock for builders invoked by the SD command.
if [[ -z ${HATOS_BUILD_LOCK_FD:-} ]]; then
    exec python3 scripts/hatos_launch.py lock -- bash "$0" "$@"
fi
if [[ ! "$root/build/.build.lock" -ef "/proc/self/fd/$HATOS_BUILD_LOCK_FD" ]]; then
    echo "HATOS build lock descriptor does not refer to this checkout" >&2
    exit 1
fi
flock -x "$HATOS_BUILD_LOCK_FD"
