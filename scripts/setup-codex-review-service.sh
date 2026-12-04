#!/usr/bin/env bash
set -euo pipefail

root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
tools=/usr/local/lib/bork-codex
state=/var/lib/bork-codex
version=0.172.0
sudo -n true
getent group bork-review >/dev/null

download=$(mktemp -d)
trap 'rm -rf -- "$download"' EXIT
npm install --prefix "$download" --ignore-scripts --no-audit --no-fund "@openai/codex@$version"
vendor="$download/node_modules/@openai/codex-linux-x64/vendor/x86_64-unknown-linux-musl"
"$vendor/bin/codex" --version | grep -Fx "codex-cli $version"

if ! id bork-codex >/dev/null 2>&1; then
    sudo -n useradd --system --user-group --home-dir "$state" --shell /usr/sbin/nologin bork-codex
fi
sudo -n install -d -m 0755 "$tools/bin"
sudo -n install -m 0755 "$vendor/bin/codex" "$vendor/bin/codex-code-mode-host" "$tools/bin/"
sudo -n install -m 0755 "$root/scripts/codex_review_worker.sh" "$tools/worker"
sudo -n install -m 0644 "$root/.github/codex-review-schema.json" "$tools/schema.json"
sudo -n install -d -o bork-codex -g bork-codex -m 0700 "$state" "$state/.codex"

cat > "$download/config.toml" <<'TOML'
forced_login_method = "chatgpt"
cli_auth_credentials_store = "file"
default_permissions = "review"
allow_login_shell = false
web_search = "disabled"

[features]
shell_snapshot = false
apps = false

[shell_environment_policy]
inherit = "none"
set = { PATH = "/usr/bin:/bin", GIT_CONFIG_GLOBAL = "/dev/null", GIT_CONFIG_NOSYSTEM = "1" }

[permissions.review.filesystem]
":minimal" = "read"
"/usr/local/lib/bork-codex/bin" = "read"

[permissions.review.filesystem.":workspace_roots"]
"." = "read"

[permissions.review.network]
enabled = false
TOML
sudo -n install -o root -g bork-codex -m 0640 "$download/config.toml" "$state/.codex/config.toml"

cat > "$download/bork-codex-review.socket" <<'UNIT'
[Unit]
Description=Bork Codex review socket

[Socket]
ListenStream=/run/bork-codex-review.sock
SocketGroup=bork-review
SocketMode=0660
Accept=yes
MaxConnections=1

[Install]
WantedBy=sockets.target
UNIT

cat > "$download/bork-codex-review@.service" <<'UNIT'
[Unit]
Description=Bork Codex review request

[Service]
Type=exec
User=bork-codex
Group=bork-codex
StateDirectory=bork-codex
StateDirectoryMode=0700
WorkingDirectory=/var/lib/bork-codex
Environment=CODEX_HOME=/var/lib/bork-codex/.codex
ExecStart=/usr/local/lib/bork-codex/worker
StandardInput=socket
StandardOutput=socket
StandardError=journal
RuntimeMaxSec=55min
UMask=0077
ProtectHome=true
ProtectSystem=strict
PrivateTmp=true
NoNewPrivileges=true
UNIT
sudo -n install -m 0644 "$download/bork-codex-review.socket" "$download/bork-codex-review@.service" /etc/systemd/system/
sudo -n systemctl daemon-reload
sudo -n systemctl enable --now bork-codex-review.socket
sudo -n systemctl is-active bork-codex-review.socket
