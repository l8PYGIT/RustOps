#!/usr/bin/env bash
set -euo pipefail

if [[ "${EUID}" -ne 0 ]]; then
  echo "error: install.sh must be run as root (e.g. sudo ./packaging/install.sh)" >&2
  exit 1
fi

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd -- "${SCRIPT_DIR}/.." && pwd)"
BIN_DEST="${RUSTOPS_BIN_DIR:-/usr/local/bin}"
SYSTEMD_DEST="${RUSTOPS_SYSTEMD_DIR:-/etc/systemd/system}"

# 1. Create system group & user `rustops` idempotently.
if ! getent group rustops >/dev/null 2>&1; then
  groupadd --system rustops
fi

if ! id -u rustops >/dev/null 2>&1; then
  useradd \
    --system \
    --gid rustops \
    --home-dir /var/lib/rustops \
    --no-create-home \
    --shell /usr/sbin/nologin \
    rustops
fi

# 2. Create directory structure with least-privilege ownership & modes.
install -d -o root -g rustops -m 0750 /etc/rustops
install -d -o rustops -g rustops -m 0750 /var/lib/rustops
install -d -o root -g rustops -m 0750 /srv/rustops
for sub in apps releases stacks backups archive; do
  install -d -o root -g rustops -m 0750 "/srv/rustops/${sub}"
done

# 3. Copy example configs only if missing (never overwrite existing config/policy).
if [[ ! -e /etc/rustops/policy.toml ]]; then
  install -o root -g root -m 0644 "${SCRIPT_DIR}/policy.example.toml" /etc/rustops/policy.toml
fi

if [[ ! -e /etc/rustops/config.toml ]]; then
  install -o root -g rustops -m 0640 "${SCRIPT_DIR}/config.example.toml" /etc/rustops/config.toml
fi

# 4. Generate 32-byte secrets key only if missing.
if [[ ! -e /etc/rustops/secrets.key ]]; then
  (
    umask 0177
    head -c 32 /dev/urandom > /etc/rustops/secrets.key
  )
  chown rustops:rustops /etc/rustops/secrets.key
  chmod 0600 /etc/rustops/secrets.key
fi

# 5. Install built binaries if present (prefer target/release, fallback target/debug).
SEARCH_DIRS=()
if [[ -n "${RUSTOPS_BUILD_DIR:-}" ]]; then
  SEARCH_DIRS+=("${RUSTOPS_BUILD_DIR}")
fi
SEARCH_DIRS+=("${REPO_ROOT}/target/release" "${REPO_ROOT}/target/debug" "${REPO_ROOT}")

install_binary() {
  local name="$1"
  for dir in "${SEARCH_DIRS[@]}"; do
    if [[ -x "${dir}/${name}" ]]; then
      install -d -m 0755 "${BIN_DEST}"
      install -o root -g root -m 0755 "${dir}/${name}" "${BIN_DEST}/${name}"
      echo "Installed ${BIN_DEST}/${name} from ${dir}/${name}"
      return 0
    fi
  done
  echo "Note: ${name} binary not found in target/{release,debug}; skipped binary install"
  return 0
}

install_binary rustops-agent
install_binary rustops-server
install_binary rustops

# 6. Install systemd units if systemd unit directory exists; never touch Nginx/firewall/Docker.
if [[ -d "${SYSTEMD_DEST}" ]]; then
  install -o root -g root -m 0644 \
    "${SCRIPT_DIR}/systemd/rustops-agent.service" \
    "${SYSTEMD_DEST}/rustops-agent.service"
  install -o root -g root -m 0644 \
    "${SCRIPT_DIR}/systemd/rustops.service" \
    "${SYSTEMD_DEST}/rustops.service"
  echo "Installed systemd units into ${SYSTEMD_DEST}"

  if command -v systemctl >/dev/null 2>&1 && [[ -d /run/systemd/system ]]; then
    systemctl daemon-reload
    echo "Reloaded systemd manager configuration"
  fi
fi

echo "RustOps installation directories and configuration verified."
if [[ "${RUSTOPS_QUIET_NEXT_STEPS:-0}" != "1" ]]; then
  echo "Next steps:"
  echo "  1. Create an admin user: sudo -u rustops ${BIN_DEST}/rustops-server init-admin --username admin"
  echo "  2. Enable & start (or restart on upgrade): sudo systemctl enable --now rustops-agent.service rustops.service"
fi
