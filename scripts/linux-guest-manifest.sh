#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
root=$PWD
guest_arch=$1
guest_bins=$2
guest_tools=$3
ssh_dir=$4
manifest=$5
source "$root/scripts/guest-tools.sh"

cat > "$manifest" <<LIST
dir /etc 755 0 0
dir /etc/xdg 755 0 0
dir /etc/hatos 755 0 0
file /etc/hatos/full-system $root/config/full-system 644 0 0
dir /etc/hatos/units 755 0 0
dir /etc/hatos/licenses 755 0 0
file /etc/hatos/licenses/brush.txt $root/config/licenses/brush.txt 644 0 0
file /etc/hatos/licenses/coreutils.txt $root/config/licenses/coreutils.txt 644 0 0
file /etc/hatos/licenses/diffutils.txt $root/config/licenses/diffutils.txt 644 0 0
file /etc/hatos/licenses/fff.txt $root/config/licenses/fff.txt 644 0 0
file /etc/hatos/licenses/ripgrep.txt $root/config/licenses/ripgrep.txt 644 0 0
file /etc/hatos/licenses/russh.txt $root/config/licenses/russh.txt 644 0 0
file /etc/hatos/licenses/webpki-roots.txt $root/config/licenses/webpki-roots.txt 644 0 0
file /etc/hatos/licenses/HATOS-GPL-2.0.txt $root/LICENSE 644 0 0
file /etc/hatos/licenses/HATOS-MIT.txt $root/LICENSE-MIT 644 0 0
file /etc/hatos/licenses/HATOS-Apache-2.0.txt $root/LICENSE-APACHE 644 0 0
dir /etc/ssh 700 0 0
file /etc/ssh/host_key $ssh_dir/host_key 600 0 0
file /etc/ssh/authorized_keys $ssh_dir/id_ed25519.pub 600 0 0
slink /etc/resolv.conf ../run/hatos/resolv.conf 777 0 0
file /etc/hosts $root/config/hosts 644 0 0
dir /run 755 0 0
dir /bin 755 0 0
dir /tmp 1777 0 0
file /bin/hff $guest_bins/hff 755 0 0
file /bin/hgit $guest_bins/hgit 755 0 0
file /bin/hrg $guest_bins/hrg 755 0 0
file /bin/brush $guest_tools/bin/brush 755 0 0
file /bin/coreutils $guest_tools/bin/coreutils 755 0 0
file /bin/diffutils $guest_tools/bin/diffutils 755 0 0
file /bin/hatos-console $guest_bins/hatos-console 755 0 0
file /bin/hatos-clock $guest_bins/hatos-clock 755 0 0
file /bin/hatos-mount $guest_bins/hatos-mount 755 0 0
file /bin/hatosctl $guest_bins/hatosctl 755 0 0
file /bin/hatos-net $guest_bins/hatos-net 755 0 0
file /bin/hatos-otel-collector $guest_bins/hatos-otel-collector 755 0 0
file /bin/hatos-obsd $guest_bins/hatos-obsd 755 0 0
file /bin/hatos-sshd $guest_bins/hatos-sshd 755 0 0
file /bin/hatos-compositor $guest_bins/hatos-compositor 755 0 0
file /bin/hatos-ui $guest_bins/hatos-ui 755 0 0
file /bin/hatos-shell $guest_bins/hatos-shell 755 0 0
dir /dev 755 0 0
nod /dev/console 600 0 0 c 5 1
dir /proc 755 0 0
dir /sys 755 0 0
dir /sysroot 755 0 0
file /init $guest_bins/hatos-init 755 0 0
LIST
if [[ $guest_arch == aarch64 ]]; then
    printf 'file /bin/check-mmc-driver %s/scripts/check-mmc-driver.sh 755 0 0\n' "$root" >> "$manifest"
elif [[ $guest_arch == x86_64 ]]; then
    printf 'file /bin/rack %s/rack 755 0 0\n' "$guest_bins" >> "$manifest"
    printf 'file /etc/hatos/app-api %s/config/app-api 644 0 0\n' "$root" >> "$manifest"
fi
for applet in "${coreutils_applets[@]}"; do
    printf 'slink /bin/%s coreutils 777 0 0\n' "$applet" >> "$manifest"
done
for applet in "${diffutils_applets[@]}"; do
    printf 'slink /bin/%s diffutils 777 0 0\n' "$applet" >> "$manifest"
done
for unit in "$root"/config/units/*; do
    printf 'file /etc/hatos/units/%s %s 644 0 0\n' "$(basename "$unit")" "$unit" >> "$manifest"
done
cat >> "$manifest" <<LIST
dir /usr/share 755 0 0
dir /usr/share/applications 755 0 0
dir /usr/share/icons 755 0 0
dir /usr/share/icons/hicolor 755 0 0
dir /usr/share/icons/hicolor/scalable 755 0 0
dir /usr/share/icons/hicolor/scalable/apps 755 0 0
LIST
for desktop in "$root"/config/applications/*.desktop; do
    printf 'file /usr/share/applications/%s %s 644 0 0\n' "$(basename "$desktop")" "$desktop" >> "$manifest"
done
for icon in "$root"/crates/hatos-ui/assets/icons/*.svg; do
    printf 'file /usr/share/icons/hicolor/scalable/apps/hatos-%s %s 644 0 0\n' "$(basename "$icon")" "$icon" >> "$manifest"
done
if [[ -n ${HATOS_JOURNAL_TLS_DIR:-} ]]; then
    tls=$(realpath -e -- "$HATOS_JOURNAL_TLS_DIR")
    cat >> "$manifest" <<LIST
dir /etc/hatos/syslog 700 0 0
file /etc/hatos/syslog/ca.pem $tls/ca.pem 600 0 0
file /etc/hatos/syslog/client.pem $tls/client.pem 600 0 0
file /etc/hatos/syslog/client.key $tls/client.key 600 0 0
LIST
fi
