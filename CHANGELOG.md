# Changelog

All notable changes to `oplus-ultra` are documented in this file.

## [1.0.0] - 2026-12-29

### Added
- **Auto-Connect on Startup:** Preloads paired KSC keys from `$XDG_CONFIG_HOME/oplus-ultra/identity.json`, combines `last_ip` fast-dial with SDP discovery (handles DHCP IP changes), uses capped backoff (`5s → 10s → 20s → 30s → 60s`), and pauses auto-reconnect after manual Disconnect.
- **Daemon `--ctl` CLI:** Added `status`, `devices`, `discovered`, `discover`, `connect`, `disconnect`, `settings`, `auto_connect`, `check_update`, `apply_update`, and `update_status`.
- **GitHub Releases Self-Updater:** SemVer 2.0 version comparison, 12-hour background check cache, mandatory `SHA256SUMS` verification, atomic binary replacement with `.bak` rollback, systemd user service restart, and GTK4 Liquid Glass banner + Settings controls.
- **User Packaging & Service:** Added `scripts/install.sh`, `scripts/uninstall.sh`, and `packaging/systemd/oplus-ultra.service` with automatic stale-socket cleanup.
- **CI/CD Workflows:** Added GitHub Actions CI (`cargo clippy` + `cargo test`) and tag-triggered Linux `x86_64` release packaging with `SHA256SUMS`.

### Changed
- Unified workspace version to `1.0.0` across `oplus-core-proto`, `oplus-ultra-daemon`, and `oplus-ultra-gui`.
