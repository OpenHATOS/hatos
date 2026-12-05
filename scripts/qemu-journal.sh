#!/usr/bin/env bash
set -euo pipefail

address=${HATOS_JOURNAL_FORWARD:-}
if [[ -z $address ]]; then
    exec "$@"
fi

tls=${HATOS_JOURNAL_TLS_DIR:-${XDG_CONFIG_HOME:-$HOME/.config}/hatos-logd/tls}
tls=$(realpath -e -- "$tls")
generator="$PWD/build/linux-qemu/usr/gen_init_cpio"
umask 077
args=("$@")
full=""
for index in "${!args[@]}"; do
    if [[ ${args[index]} == -initrd ]]; then
        full=${args[index+1]}
        unset 'args[index]' 'args[index+1]'
        break
    fi
done
initrd=$(mktemp "$tls/.guest.XXXXXX")
trap 'rm -f -- "$initrd"' EXIT
if [[ -n $full ]]; then
    cat -- "$full" > "$initrd"
fi
(
    cd "$tls"
    "$generator" - <<'LIST'
dir /etc/hatos/syslog 700 0 0
file /etc/hatos/syslog/ca.pem ca.pem 600 0 0
file /etc/hatos/syslog/client.pem client.pem 600 0 0
file /etc/hatos/syslog/client.key client.key 600 0 0
LIST
) >> "$initrd"
mv -fT -- "$initrd" "$tls/guest.cpio"
trap - EXIT

for index in "${!args[@]}"; do
    if [[ ${args[index]} == -append ]]; then
        args[index+1]+=" hatos.journal_forward=$address hatos.clock_unix=$(date +%s)"
        exec "${args[@]}" -initrd "$tls/guest.cpio"
    fi
done
echo "qemu-journal: missing QEMU -append argument" >&2
exit 1
