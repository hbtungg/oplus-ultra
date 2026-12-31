#!/usr/bin/env bash
set -euo pipefail

# Oplus Ultra user-level uninstaller
# Preserves $XDG_CONFIG_HOME/oplus-ultra/ unless --purge-config is passed.

BIN_DIR="${HOME}/.local/bin"
APP_DIR="${HOME}/.local/share/applications"
ICON_DIR="${HOME}/.local/share/icons/hicolor/scalable/apps"
SYSTEMD_DIR="${HOME}/.config/systemd/user"
CONFIG_DIR="${XDG_CONFIG_HOME:-$HOME/.config}/oplus-ultra"
CACHE_DIR="${XDG_CACHE_HOME:-$HOME/.cache}/oplus-ultra"
APP_ID="io.github.ruyan_lyu.OplusUltra"
SERVICE_NAME="oplus-ultra.service"

PURGE_CONFIG=0
for arg in "$@"; do
    case "$arg" in
        --purge-config) PURGE_CONFIG=1 ;;
        -h|--help)
            echo "Usage: $0 [--purge-config]"
            exit 0
            ;;
        *)
            echo "Unknown option: $arg" >&2
            exit 1
            ;;
    esac
done

if command -v systemctl >/dev/null 2>&1; then
    echo "==> Stopping and disabling ${SERVICE_NAME}..."
    systemctl --user disable --now "${SERVICE_NAME}" 2>/dev/null || true
    systemctl --user disable --now oplus-ultra-daemon.service 2>/dev/null || true
fi

echo "==> Removing installed binaries, desktop entry, icon, and service unit..."
rm -f \
    "${BIN_DIR}/oplus-ultra-daemon" \
    "${BIN_DIR}/oplus-ultra-daemon.bak" \
    "${BIN_DIR}/oplus-ultra-gui" \
    "${BIN_DIR}/oplus-ultra-gui.bak" \
    "${APP_DIR}/${APP_ID}.desktop" \
    "${ICON_DIR}/${APP_ID}.svg" \
    "${SYSTEMD_DIR}/${SERVICE_NAME}" \
    "${SYSTEMD_DIR}/oplus-ultra-daemon.service"

if command -v systemctl >/dev/null 2>&1; then
    systemctl --user daemon-reload 2>/dev/null || true
fi
if command -v update-desktop-database >/dev/null 2>&1; then
    update-desktop-database "$APP_DIR" >/dev/null 2>&1 || true
fi
if command -v gtk-update-icon-cache >/dev/null 2>&1; then
    gtk-update-icon-cache -f -t "${HOME}/.local/share/icons/hicolor" >/dev/null 2>&1 || true
fi

rm -rf "${CACHE_DIR}"

if [[ "$PURGE_CONFIG" -eq 1 ]]; then
    echo "==> Purging configuration directory ${CONFIG_DIR}..."
    rm -rf "${CONFIG_DIR}"
else
    echo "==> Preserved user config in ${CONFIG_DIR} (pass --purge-config to remove)."
fi

echo "Uninstalled Oplus Ultra."
