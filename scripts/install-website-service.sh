#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)"
LISTEN="${LISTEN:-0.0.0.0:8080}"
SERVICE_NAME="${SERVICE_NAME:-amafu-website}"
INSTALL_PREFIX="${INSTALL_PREFIX:-/usr/local}"
RELEASES_DIR="${RELEASES_DIR:-$ROOT/target/lab-release}"
DOCS_DIR="${DOCS_DIR:-$ROOT/docs}"
SERVICE_USER="${SERVICE_USER:-${SUDO_USER:-ubuntu}}"
SERVICE_GROUP="${SERVICE_GROUP:-$SERVICE_USER}"

if [[ "${EUID}" -ne 0 ]]; then
  echo "Run as root" >&2
  exit 1
fi

if ! id "$SERVICE_USER" >/dev/null 2>&1; then
  echo "User not found: $SERVICE_USER" >&2
  exit 1
fi

(cd "$ROOT" && cargo build --release -p amafu-website)
install -d "$INSTALL_PREFIX/bin"
install -m 0755 "$ROOT/target/release/amafu-website" "$INSTALL_PREFIX/bin/amafu-website"

cat > "/etc/systemd/system/${SERVICE_NAME}.service" <<UNIT
[Unit]
Description=Amafu website
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
User=${SERVICE_USER}
Group=${SERVICE_GROUP}
ExecStart=${INSTALL_PREFIX}/bin/amafu-website serve --listen ${LISTEN} --releases-dir ${RELEASES_DIR} --docs-dir ${DOCS_DIR}
Restart=always
RestartSec=2
WorkingDirectory=/var/lib/${SERVICE_NAME}

[Install]
WantedBy=multi-user.target
UNIT

install -d -o "$SERVICE_USER" -g "$SERVICE_GROUP" "/var/lib/${SERVICE_NAME}"
systemctl daemon-reload
systemctl enable "${SERVICE_NAME}.service"
systemctl restart "${SERVICE_NAME}.service"
systemctl --no-pager --full status "${SERVICE_NAME}.service" | sed -n '1,12p'
IP="$(hostname -I | awk '{print $1}')"
echo "Website URL: http://${IP}:${LISTEN##*:}/"
