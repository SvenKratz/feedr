Feedr 0.1.13 hardens long-running session tracking, agent publishing delivery, and broker responsiveness, and adds optional Herdr clipboard sync.

- **Reliable Herdr session monitoring**: Feedr now waits up to 6 seconds per Herdr snapshot with 3-failure disconnect hysteresis, preventing brief stalls from flapping sessions offline. Per-socket supervision serializes refreshes, auto-monitors dynamically discovered `HERDR_SOCKET_PATH` sockets, retires closed named sockets, drains buffered events cleanly, and keeps session identity stable across reconnects, agent-detection flicker, and duplicate native session IDs.
- **Zero-lost agent publishing**: Partial MCP `context` payloads (such as `{cwd, agent}`) now preserve inherited Herdr pane identity instead of splitting into offline sessions. Publishing adopts `native_session_id` when Herdr has not reported it yet, falls back to durable provisional sessions if Herdr is temporarily slow, keeps standalone sessions intact across working-directory changes, and retries transient broker disconnects with automatic idempotency keys.
- **Faster, non-blocking live delivery**: The local broker now runs on a `tokio` Unix-socket server with a persistent push stream (`desktop.subscribe`) for the desktop app, decoupled read/write SQLite locks, batched WAL transactions, incremental desktop indexing with background file-availability workers, and rotating `broker.log` files. Posted sessions stay visible in the sidebar regardless of open columns or active filters.
- **Herdr clipboard sync**: With the optional Herdr clipboard bridge, text copied from a local Herdr pane appears as a **Clipboard** card in that pane's feed, controlled under **feedr → Settings → Sync Herdr clipboard**.
- **Diagnostics**: **Herdr connections** and `feedr doctor` now report subscription state, last event time, reconnect counts, broker PID/version/uptime, and desktop index lag.

### Updating

On macOS and portable installations, the running app checks GitHub automatically. Open **?** and use the version button to check immediately. Feedr verifies the platform archive and restarts after installing the update. For existing Debian installations, download the new `.deb` and install it through apt.

### Downloads

| Platform | Installer |
|---|---|
| macOS 14+, Apple Silicon | `feedr-v0.1.13-macos-aarch64.dmg` |
| macOS 14+, Intel | `feedr-v0.1.13-macos-x86_64.dmg` |
| Debian 12+ / Ubuntu 24.04+, Intel/AMD 64-bit | `feedr_0.1.13_amd64.deb` |
| Debian 12+ / Ubuntu 24.04+, ARM 64-bit | `feedr_0.1.13_arm64.deb` |
| Source | `feedr-v0.1.13-src.tar.gz` or `feedr-v0.1.13-src.zip` |

**macOS** — Drag Feedr from the DMG into Applications. For PDF and video previews, install the media dependencies with `brew install poppler mpv ffmpeg`. The DMGs use ad-hoc signatures. Gatekeeper may block them because they lack Developer ID signing and notarization. Use **feedr → Install CLI…** to add the terminal command.

**Linux** — Install with `sudo apt install ./feedr_0.1.13_amd64.deb` or use the arm64 package. Apt resolves desktop and media dependencies. Launch from the application menu or run `feedr gui`. Release testing covers X11 under Xvfb. Wayland coverage is pending real-desktop testing.

Portable updater archives, source archives, dependency notices, and SHA-256 checksums accompany the installers. Building from source requires Rust and public crate-registry access. The telemetry documentation covers the anonymous install event, opt-in daily statistics, and how to disable both. [Telemetry documentation](https://github.com/SvenKratz/feedr/blob/v0.1.13/TELEMETRY.md)
