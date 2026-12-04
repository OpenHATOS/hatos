#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
umask 077

config_home=${XDG_CONFIG_HOME:-$HOME/.config}
config="$config_home/hatos-logd"
install -d -m 700 "$config"
exec 9>"$config/install.lock"
flock 9

extra_ips=()
if [[ -n ${HATOS_LOGD_EXTRA_IPS:-} ]]; then
    IFS=',' read -r -a extra_ips <<< "$HATOS_LOGD_EXTRA_IPS"
fi

need_tls=0
if [[ ! -d "$config/tls" ]]; then
    need_tls=1
else
    for ip in "${extra_ips[@]}"; do
        [[ -n $ip ]] || continue
        if ! openssl verify -x509_strict -purpose sslserver -verify_ip "$ip" \
            -CAfile "$config/tls/ca.pem" "$config/tls/server.pem" >/dev/null 2>&1; then
            need_tls=1
            break
        fi
    done
fi

if [[ $need_tls == 1 ]]; then
    san='IP:127.0.0.1,IP:10.0.2.2'
    for ip in "${extra_ips[@]}"; do
        [[ -n $ip ]] || continue
        san+=",IP:$ip"
    done
    stage=$(mktemp -d "$config/.tls.XXXXXX")
    trap 'rm -rf -- "$stage"' EXIT
    openssl req -new -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -noenc \
        -days 3650 -subj '/CN=HATOS development syslog CA' \
        -addext 'basicConstraints=critical,CA:TRUE,pathlen:0' \
        -addext 'keyUsage=critical,keyCertSign,cRLSign' \
        -addext 'subjectKeyIdentifier=hash' \
        -keyout "$stage/ca.key" -out "$stage/ca.pem"
    for role in server client; do
        openssl req -new -newkey ec -pkeyopt ec_paramgen_curve:P-256 -noenc \
            -subj "/CN=hatos-syslog-$role" -keyout "$stage/$role.key" -out "$stage/$role.csr"
        extensions="$stage/$role.ext"
        printf '%s\n' 'basicConstraints=critical,CA:FALSE' 'keyUsage=critical,digitalSignature' \
            'subjectKeyIdentifier=hash' 'authorityKeyIdentifier=keyid:always' > "$extensions"
        if [[ $role == server ]]; then
            printf '%s\n' 'extendedKeyUsage=serverAuth' "subjectAltName=$san" >> "$extensions"
        else
            printf '%s\n' 'extendedKeyUsage=clientAuth' >> "$extensions"
        fi
        openssl x509 -req -in "$stage/$role.csr" -CA "$stage/ca.pem" -CAkey "$stage/ca.key" \
            -days 1095 -extfile "$extensions" -out "$stage/$role.pem"
        rm -- "$stage/$role.csr" "$extensions"
    done
    for ip in 127.0.0.1 10.0.2.2 "${extra_ips[@]}"; do
        [[ -n $ip ]] || continue
        openssl verify -x509_strict -purpose sslserver -verify_ip "$ip" \
            -CAfile "$stage/ca.pem" "$stage/server.pem"
    done
    openssl verify -x509_strict -purpose sslclient -CAfile "$stage/ca.pem" "$stage/client.pem"
    # This CA is dedicated to the generated pair. Its signing key is unnecessary at runtime.
    rm -- "$stage/ca.key"
    if [[ -d "$config/tls" ]]; then
        rm -rf -- "$config/tls"
    fi
    mv -T -- "$stage" "$config/tls"
    trap - EXIT
fi

install -d "$HOME/.local/bin" "$config_home/systemd/user"
binary=$(mktemp "$HOME/.local/bin/.hatos-logd.XXXXXX")
trap 'rm -f -- "$binary"' EXIT
install -m 0755 target/release/hatos-logd "$binary"
mv -fT -- "$binary" "$HOME/.local/bin/hatos-logd"
install -m 0644 config/systemd-user/hatos-logd.service "$config_home/systemd/user/hatos-logd.service"
dropin_dir="$config_home/systemd/user/hatos-logd.service.d"
if [[ -n ${HATOS_LOGD_BIND:-} ]]; then
    install -d "$dropin_dir"
    printf '[Service]\nEnvironment=HATOS_LOGD_BIND=%s\n' "$HATOS_LOGD_BIND" > "$dropin_dir/listen.conf"
    chmod 0644 "$dropin_dir/listen.conf"
elif [[ -f "$dropin_dir/listen.conf" ]]; then
    rm -f -- "$dropin_dir/listen.conf"
fi
systemctl --user daemon-reload
systemctl --user enable hatos-logd.service
systemctl --user restart hatos-logd.service
systemctl --user is-active hatos-logd.service
