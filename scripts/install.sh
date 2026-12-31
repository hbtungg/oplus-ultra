#!/usr/bin/env bash
set -euo pipefail

# Oplus Ultra user-level installer
# Installs binaries, desktop entry, icon, and systemd user service without touching
# existing user config ($XDG_CONFIG_HOME/oplus-ultra/identity.json, oshare_mtls.json).

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BIN_DIR="${HOME}/.local/bin"
APP_DIR="${HOME}/.local/share/applications"
ICON_DIR="${HOME}/.local/share/icons/hicolor/scalable/apps"
SYSTEMD_DIR="${HOME}/.config/systemd/user"
APP_ID="io.github.ruyan_lyu.OplusUltra"
SERVICE_NAME="oplus-ultra.service"

NO_BUILD=0
SKIP_SERVICE=0
for arg in "$@"; do
    case "$arg" in
        --no-build) NO_BUILD=1 ;;
        --skip-service) SKIP_SERVICE=1 ;;
        -h|--help)
            echo "Usage: $0 [--no-build] [--skip-service]"
            exit 0
            ;;
        *)
            echo "Unknown option: $arg" >&2
            exit 1
            ;;
    esac
done

if [[ "$NO_BUILD" -eq 0 ]]; then
    echo "==> Building release binaries..."
    (cd "$ROOT_DIR" && cargo build --release --workspace)
fi

DAEMON_SRC="${ROOT_DIR}/target/release/oplus-ultra-daemon"
GUI_SRC="${ROOT_DIR}/target/release/oplus-ultra-gui"
if [[ ! -x "$DAEMON_SRC" || ! -x "$GUI_SRC" ]]; then
    echo "Error: release binaries not found in ${ROOT_DIR}/target/release" >&2
    exit 1
fi

echo "==> Installing binaries to ${BIN_DIR}..."
mkdir -p "$BIN_DIR" "$APP_DIR" "$ICON_DIR" "$SYSTEMD_DIR"

# Atomic install via temporary file + mv so a running daemon binary is never ETXTBSY.
install -m 0755 "$DAEMON_SRC" "${BIN_DIR}/oplus-ultra-daemon.new"
mv -f "${BIN_DIR}/oplus-ultra-daemon.new" "${BIN_DIR}/oplus-ultra-daemon"

install -m 0755 "$GUI_SRC" "${BIN_DIR}/oplus-ultra-gui.new"
mv -f "${BIN_DIR}/oplus-ultra-gui.new" "${BIN_DIR}/oplus-ultra-gui"

echo "==> Installing icon and desktop entry..."
install -m 0644 \
    "${ROOT_DIR}/assets/icons/${APP_ID}.svg" \
    "${ICON_DIR}/${APP_ID}.svg"

sed "s|^Exec=.*|Exec=${BIN_DIR}/oplus-ultra-gui|" \
    "${ROOT_DIR}/packaging/desktop/${APP_ID}.desktop" \
    > "${APP_DIR}/${APP_ID}.desktop"
chmod 0644 "${APP_DIR}/${APP_ID}.desktop"

if command -v update-desktop-database >/dev/null 2>&1; then
    update-desktop-database "$APP_DIR" >/dev/null 2>&1 || true
fi
if command -v gtk-update-icon-cache >/dev/null 2>&1; then
    gtk-update-icon-cache -f -t "${HOME}/.local/share/icons/hicolor" >/dev/null 2>&1 || true
fi

echo "==> Installing systemd user service (${SERVICE_NAME})..."
install -m 0644 \
    "${ROOT_DIR}/packaging/systemd/${SERVICE_NAME}" \
    "${SYSTEMD_DIR}/${SERVICE_NAME}"

if [[ "$SKIP_SERVICE" -eq 0 ]] && command -v systemctl >/dev/null 2>&1; then
    # Import Wayland / PipeWire / D-Bus environment for the user manager.
    systemctl --user import-environment \
        WAYLAND_DISPLAY DISPLAY XDG_CURRENT_DESKTOP XDG_RUNTIME_DIR DBUS_SESSION_BUS_ADDRESS \
        2>/dev/null || true
    systemctl --user daemon-reload
    # Stop conflicting/legacy unit names if present
    for legacy_unit in oplus-ultra-daemon.service oplus-connect-daemon.service; do
        if systemctl --user is-active --quiet "$legacy_unit" 2>/dev/null || systemctl --user is-enabled --quiet "$legacy_unit" 2>/dev/null; then
            systemctl --user disable --now "$legacy_unit" 2>/dev/null || true
        fi
    done
    systemctl --user enable --now "${SERVICE_NAME}"
    systemctl --user restart "${SERVICE_NAME}"
    echo "==> Service status:"
    systemctl --user --no-pager -l status "${SERVICE_NAME}" | head -n 15 || true
fi

echo ""
echo "Installed Oplus Ultra successfully!"
echo "  Daemon : ${BIN_DIR}/oplus-ultra-daemon"
echo "  GUI    : ${BIN_DIR}/oplus-ultra-gui"
echo "  Service: ${SYSTEMD_DIR}/${SERVICE_NAME}"
echo "  Config : ${XDG_CONFIG_HOME:-$HOME/.config}/oplus-ultra (preserved)"
