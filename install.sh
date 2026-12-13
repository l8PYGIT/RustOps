#!/usr/bin/env bash
set -euo pipefail

REPO="${RUSTOPS_REPO:-l8PYGIT/RustOps}"
REQUESTED_VERSION="${RUSTOPS_VERSION:-latest}"
BIN_DEST="${RUSTOPS_BIN_DIR:-/usr/local/bin}"

if [[ "${EUID}" -ne 0 ]]; then
  echo "error: RustOps installer must be run as root." >&2
  echo "Run: curl -fsSL https://raw.githubusercontent.com/${REPO}/main/install.sh | sudo bash" >&2
  exit 1
fi

OS="$(uname -s)"
ARCH="$(uname -m)"

if [[ "${OS}" != "Linux" ]]; then
  echo "error: unsupported OS '${OS}'. RustOps runs on Linux." >&2
  exit 1
fi

case "${ARCH}" in
  x86_64|amd64)
    TARGET_ARCH="x86_64"
    ;;
  *)
    echo "error: unsupported architecture '${ARCH}'." >&2
    echo "Prebuilt releases currently support linux-x86_64 only. Build from source: https://github.com/${REPO}#build-from-source" >&2
    exit 1
    ;;
esac

for cmd in curl tar sha256sum mktemp install awk; do
  if ! command -v "${cmd}" >/dev/null 2>&1; then
    echo "error: required command '${cmd}' is not installed." >&2
    exit 1
  fi
done

if [[ "${REQUESTED_VERSION}" == "latest" ]]; then
  EFFECTIVE_URL="$(
    curl -fsSL --proto '=https' --tlsv1.2 --retry 3 \
      -o /dev/null -w '%{url_effective}' \
      "https://github.com/${REPO}/releases/latest"
  )"
  if [[ "${EFFECTIVE_URL}" != *"/releases/tag/"* ]]; then
    echo "error: could not resolve latest release tag from ${EFFECTIVE_URL}" >&2
    exit 1
  fi
  TAG="${EFFECTIVE_URL##*/}"
else
  TAG="${REQUESTED_VERSION}"
fi

if [[ ! "${TAG}" =~ ^v[0-9A-Za-z._-]+$ ]]; then
  echo "error: invalid release version tag '${TAG}' (expected format like v1.0.0)." >&2
  exit 1
fi

ARCHIVE="rustops-${TAG}-linux-${TARGET_ARCH}.tar.gz"
BASE_URL="https://github.com/${REPO}/releases/download/${TAG}"

TMP_DIR="$(mktemp -d)"
cleanup() {
  rm -rf -- "${TMP_DIR}"
}
trap cleanup EXIT

echo "Downloading RustOps ${TAG} (${OS}/${TARGET_ARCH}) from ${REPO}..."
curl -fsSL --proto '=https' --tlsv1.2 --retry 3 \
  "${BASE_URL}/${ARCHIVE}" -o "${TMP_DIR}/${ARCHIVE}"
curl -fsSL --proto '=https' --tlsv1.2 --retry 3 \
  "${BASE_URL}/SHA256SUMS.txt" -o "${TMP_DIR}/SHA256SUMS.txt"

if ! awk -v file="${ARCHIVE}" '$2 == file && $1 ~ /^[0-9a-fA-F]{64}$/ { found = 1 } END { exit !found }' "${TMP_DIR}/SHA256SUMS.txt"; then
  echo "error: SHA256SUMS.txt does not contain a valid checksum entry for ${ARCHIVE}" >&2
  exit 1
fi

echo "Verifying SHA-256 checksum..."
(
  cd "${TMP_DIR}"
  sha256sum -c SHA256SUMS.txt
)

mkdir -p "${TMP_DIR}/bundle"
tar --no-same-owner --no-same-permissions -xzf "${TMP_DIR}/${ARCHIVE}" -C "${TMP_DIR}/bundle"

if [[ ! -f "${TMP_DIR}/bundle/packaging/install.sh" ]]; then
  echo "error: release archive is missing packaging/install.sh" >&2
  exit 1
fi

RUSTOPS_BUILD_DIR="${TMP_DIR}/bundle" RUSTOPS_QUIET_NEXT_STEPS=1 bash "${TMP_DIR}/bundle/packaging/install.sh"

for bin in rustops-agent rustops-server rustops; do
  if [[ ! -x "${BIN_DEST}/${bin}" ]]; then
    echo "error: expected binary ${BIN_DEST}/${bin} was not installed." >&2
    exit 1
  fi
done

echo ""
echo "RustOps ${TAG} installed cleanly."
echo "Next steps:"
echo "  1. Review adoption policy: sudo nano /etc/rustops/policy.toml"
echo "  2. Create an admin user:   sudo -u rustops ${BIN_DEST}/rustops-server init-admin --username admin"
echo "  3. Enable & start units:   sudo systemctl enable --now rustops-agent.service rustops.service"
echo "  4. Open via SSH tunnel:    ssh -L 8440:127.0.0.1:8440 user@your-server  (then http://127.0.0.1:8440)"
