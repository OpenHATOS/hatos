#!/usr/bin/env bash
# Install OpenObserve (Podman quadlet) and the mutual-TLS gateway as systemd user services on Kudzu.
set -euo pipefail
cd "$(dirname "$0")/.."
umask 077

config_home=${XDG_CONFIG_HOME:-$HOME/.config}
tls="$config_home/hatos-logd/tls"
for file in ca.pem server.pem server.key; do
    if [[ ! -f "$tls/$file" ]]; then
        echo "missing $tls/$file: run 'just journal-install' first to create the development certificates" >&2
        exit 1
    fi
done

credentials_dir="$config_home/hatos-openobserve"
install -d -m 700 "$credentials_dir"
exec 9>"$credentials_dir/install.lock"
flock 9
if [[ ! -f "$credentials_dir/credentials.env" ]]; then
    # OpenObserve requires lower case, upper case, a digit and a special character.
    # Only `_` and `-` are used as specials so the value is safe in an EnvironmentFile and in Basic auth.
    until [[ ${password:-} =~ [a-z] && $password =~ [A-Z] && $password =~ [0-9] && $password =~ [_-] ]]; do
        password=$(openssl rand -base64 96 | tr -dc 'A-Za-z0-9' | head -c 30)$(openssl rand -base64 8 | tr -dc 'A-Za-z0-9' | head -c 1)
        password=${password:0:15}_${password:15}
    done
    stage=$(mktemp "$credentials_dir/.credentials.XXXXXX")
    printf 'ZO_ROOT_USER_EMAIL=admin@hatos.local\nZO_ROOT_USER_PASSWORD=%s\n' "$password" > "$stage"
    chmod 0600 "$stage"
    mv -T -- "$stage" "$credentials_dir/credentials.env"
fi

install -d "$HOME/.local/bin" "$config_home/systemd/user" "$config_home/containers/systemd"
binary=$(mktemp "$HOME/.local/bin/.hatos-otel-gateway.XXXXXX")
trap 'rm -f -- "$binary"' EXIT
install -m 0755 target/release/hatos-otel-gateway "$binary"
mv -fT -- "$binary" "$HOME/.local/bin/hatos-otel-gateway"
mcp_binary=$(mktemp "$HOME/.local/bin/.hatos-mcp.XXXXXX")
trap 'rm -f -- "$binary" "$mcp_binary"' EXIT
install -m 0755 target/release/hatos-mcp "$mcp_binary"
mv -fT -- "$mcp_binary" "$HOME/.local/bin/hatos-mcp"
install -m 0644 config/systemd-user/hatos-mcp.service "$config_home/systemd/user/hatos-mcp.service"
install -m 0644 config/systemd-user/hatos-otel-gateway.service "$config_home/systemd/user/hatos-otel-gateway.service"
install -m 0644 config/systemd-user/hatos-openobserve.container "$config_home/containers/systemd/hatos-openobserve.container"

dropin_dir="$config_home/systemd/user/hatos-otel-gateway.service.d"
if [[ -n ${HATOS_OTEL_BIND:-} ]]; then
    install -d "$dropin_dir"
    printf '[Service]\nEnvironment=HATOS_OTEL_BIND=%s\n' "$HATOS_OTEL_BIND" > "$dropin_dir/listen.conf"
    chmod 0644 "$dropin_dir/listen.conf"
elif [[ -f "$dropin_dir/listen.conf" ]]; then
    rm -f -- "$dropin_dir/listen.conf"
fi

if [[ $(loginctl show-user "$USER" -p Linger --value 2>/dev/null || true) != yes ]]; then
    loginctl enable-linger "$USER" || echo "could not enable lingering: services stop when you log out" >&2
fi

systemctl --user daemon-reload
systemctl --user enable hatos-mcp.service >/dev/null
systemctl --user restart hatos-openobserve.service hatos-otel-gateway.service hatos-mcp.service
systemctl --user is-active hatos-openobserve.service hatos-otel-gateway.service hatos-mcp.service
python3 scripts/import-dashboards.py
