#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."
umask 077

config_home=${XDG_CONFIG_HOME:-$HOME/.config}
config="$config_home/hatos-logd"
install -d -m 700 "$config"
exec 9>"$config/install.lock"
flock 9

if [[ ! -d "$config/tls" ]]; then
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
            printf '%s\n' 'extendedKeyUsage=serverAuth' 'subjectAltName=IP:127.0.0.1,IP:10.0.2.2' >> "$extensions"
        else
            printf '%s\n' 'extendedKeyUsage=clientAuth' >> "$extensions"
        fi
        openssl x509 -req -in "$stage/$role.csr" -CA "$stage/ca.pem" -CAkey "$stage/ca.key" \
            -days 1095 -extfile "$extensions" -out "$stage/$role.pem"
        rm -- "$stage/$role.csr" "$extensions"
    done
    openssl verify -x509_strict -purpose sslserver -verify_ip 10.0.2.2 \
        -CAfile "$stage/ca.pem" "$stage/server.pem"
    openssl verify -x509_strict -purpose sslclient -CAfile "$stage/ca.pem" "$stage/client.pem"
    # This CA is dedicated to the generated pair. Its signing key is unnecessary at runtime.
    rm -- "$stage/ca.key"
    mv -T -- "$stage" "$config/tls"
    trap - EXIT
fi

install -d "$HOME/.local/bin" "$config_home/systemd/user"
binary=$(mktemp "$HOME/.local/bin/.hatos-logd.XXXXXX")
trap 'rm -f -- "$binary"' EXIT
install -m 0755 target/release/hatos-logd "$binary"
mv -fT -- "$binary" "$HOME/.local/bin/hatos-logd"
install -m 0644 config/systemd-user/hatos-logd.service "$config_home/systemd/user/hatos-logd.service"
systemctl --user daemon-reload
systemctl --user enable hatos-logd.service
systemctl --user restart hatos-logd.service
systemctl --user is-active hatos-logd.service
