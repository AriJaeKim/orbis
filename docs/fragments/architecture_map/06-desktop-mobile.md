## Desktop (Tauri) & Android/Mobile Shells

- Desktop starts at `desktop/src/main.tsx` → `App.tsx`. Top-level directories include `__tests__`, `app`, `components`, `generated`, `lib`, `panelWorkbench`, `settings`, `styles`, `timeline`.
- Native entry at `desktop/src-tauri/src/main.rs`. Follow `lib.rs` and `daemon_client.rs` for daemon calls.
- Tauri IPC registers 79 `#[tauri::command]` handlers across `daemon_client/event_channel.rs` (1), `daemon_start.rs` (1), `human_ipc.rs` (8), `lib.rs` (39), `license_diag.rs` (4), `lifecycle_ipc.rs` (9), `mailbox_ipc.rs` (5), `media_ipc.rs` (5), `release_ipc.rs` (4), `updates.rs` (2), `window_shell.rs` (1), plus `panel_ipc.rs` (`daemon_panel_request`, 91 allowlisted `PANEL_ROUTES`).
- Android APK build entrypoints include `android/build_apk.py`, `android/fw-app/build_fw_apk.py`. Each shell has its own AndroidManifest.xml.
- The iOS WebView shell starts at `ios/FleetWatchApp/Sources/FleetWatchApp.swift` and embeds the web UI in WKWebView.
- Expo Mobile starts at `mobile/index.ts` → `mobile/src/App.tsx`. Build profiles live in `mobile/eas.json`.
