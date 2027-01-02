# Remote access and desktop control from your phone

Orbis supports two distinct remote paths over a private [Tailscale](https://tailscale.com/download) network:

1. **Private Orbis dashboard & daemon API (`fw-daemon` + Tailscale Serve):** reach `Now`, `Chat`, `Work`, and `System` from the native Android app (`com.fleetwatch.app`), the [iOS WebView shell](../ios/README.md), Expo Mobile, or a phone browser without exposing ports to the public internet.
2. **Whole-screen Windows Remote Desktop (manual OS setup):** control the host PC's desktop directly over Tailscale using Microsoft's **Remote Desktop** host and **Windows App** viewer. Screen and keyboard traffic travel directly between the phone and Windows, never through `fw-daemon`.

See [Native `fw-daemon` polling and Tailscale Serve](#native-fw-daemon-polling-and-tailscale-serve), [Checking a link](#checking-a-link), and [The phone button](#the-phone-button) for what Orbis ships.

## What Orbis never does

- It never changes Windows firewall, Remote Desktop, power, sign-in, or Tailscale Serve configuration automatically. You run every network and OS command yourself.
- It never opens a public port, starts an OS remote-desktop service, or stores Windows account credentials.
- It never polls Windows RDP session state (`remote_desktop` and `remote_alert` from the pre-Rust Python runtime are retired) and never sends hostnames, usernames, or prompt text in push alerts.
- It never sends a saved `rdp://` link over the network; the legacy Android companion keeps its link on the phone and hands it only to Windows App.

## Native `fw-daemon` polling and Tailscale Serve

`fw-daemon` binds its HTTP listener to loopback (`127.0.0.1`, e.g. `fw-daemon --run --web --port 39180`). To expose the dashboard privately to devices on your tailnet:

1. **Initialize Orbis login locally:** run `fleet-watch auth init` in a terminal on the host computer and store the one-time recovery codes offline (see [Browser sign-in](SETUP.md#browser-sign-in)).
2. **Enable Tailscale Serve HTTPS:** map a private tailnet HTTPS port (default `8444`) to the loopback daemon port:
   ```sh
   tailscale serve --bg --https=8444 http://127.0.0.1:39180
   ```
3. **Inspect status via `GET /v1/tailscale/status` (or `fw-daemon --doctor`):** `fw-daemon` polls the local `tailscaled` LocalAPI read-only (Windows named pipe `\\.\pipe\ProtectedPrefix\Administrators\Tailscale\tailscaled` or Unix `/var/run/tailscale/tailscaled.sock`, with a bounded 2-second timeout and 2 MiB response cap; macOS GUI installs fall back to the bundled `Tailscale` CLI only when no socket exists). The route reports connection state, online/total peer counts, the redacted `.ts.net` MagicDNS hostname, active HTTPS Serve ports, a derived `https://<pc>.<tailnet>.ts.net:8444` pairing URL, and setup `next_steps`.
4. **Pair mobile clients and sync:** phones exchange a pairing token (`POST /v1/pairing/device`) for an encrypted, individually revocable device key that survives restarts and expires after 90 idle days. Connected clients receive live updates over `/v1/events/stream` (SSE), `/v1/sync/stream` (OBP/1 WebSocket), and ETag-cached `GET /v1/live` polls.
5. **Optional opaque push alerts (`POST /v1/push/register` / `POST /v1/push/unregister`):** register a private HTTPS or UnifiedPush/ntfy relay endpoint under **System → Push alerts** (or pair the Android app to register UnifiedPush automatically; restrict tailnet relays with `ORBIS_PUSH_TAILNET_RELAYS`). On ESTOP activation, high-risk/critical approvals, or critical memory pressure, `fw-daemon` sends only a random event ID and severity — never hostnames, usernames, or thread contents.

---

## Whole-screen Windows Remote Desktop

### What you need

- **Windows 10 or 11 Pro, Enterprise, or Education** on the PC. Windows Home cannot host Remote Desktop; use [Chrome Remote Desktop](#chrome-remote-desktop) instead.
- An iPhone or an Android phone.
- One Tailscale account for both devices, with two-factor authentication enabled.

### 1. Set up the PC (once)

1. **Tailscale.** Install from <https://tailscale.com/download> and sign in:
   - Enable two-factor authentication on your Tailscale identity provider.
   - Optional: disable key expiry for this PC in the Tailscale admin console (keys expire every 180 days by default).
   - Leave **Run Unattended** off (Tailscale tray icon → Preferences) unless you need access after a reboot before local sign-in. A locked screen still counts as signed in.
2. **Turn on Remote Desktop.** Open **Settings → System → Remote Desktop**, enable it, and keep **Require devices to use Network Level Authentication to connect** enabled.
3. **Restrict the firewall to Tailscale.** Default Windows RDP firewall rules allow any interface. In an elevated PowerShell:

   ```powershell
   Set-NetFirewallRule -Name RemoteDesktop-UserMode-In-TCP,RemoteDesktop-UserMode-In-UDP `
     -InterfaceAlias Tailscale -RemoteAddress 100.64.0.0/10,fd7a:115c:a1e0::/48
   Disable-NetFirewallRule -Name RemoteDesktop-Shadow-In-TCP,RemoteDesktop-In-TCP-WSS
   ```

   - Both `-InterfaceAlias Tailscale` and `-RemoteAddress` are required (`100.64.0.0/10` is shared CGNAT space; check `Get-NetAdapter` if your Tailscale adapter has a different alias).
   - Never forward port 3389 on your router.
   - Verify the rules (and re-verify after major Windows updates or toggling Remote Desktop):

     ```powershell
     Get-NetFirewallRule -Name RemoteDesktop-* | Format-Table Name, Enabled, Profile
     Get-NetFirewallRule -Name RemoteDesktop-UserMode-In-TCP | Get-NetFirewallAddressFilter
     Get-NetFirewallRule -Name RemoteDesktop-UserMode-In-TCP | Get-NetFirewallInterfaceFilter
     ```

4. **Sign in once with your Windows password.** Remote Desktop requires a password rather than a Windows Hello PIN/biometric. In **Settings → Accounts → Sign-in options**, turn off **For improved security, only allow Windows Hello sign-in for Microsoft accounts on this device** if enabled, then sign in once with the password.
5. **Prevent sleep on AC power.** In **Settings → System → Power → Screen, sleep & hibernate timeouts**, set **When plugged in, put my device to sleep after** to **Never**. Screen lock/turn-off remains safe.
6. **Optional Tailscale ACL.** Restrict port `3389` on this PC to your phone's node in the Tailscale admin Access Controls.

### 2. Set up the phone (once)

1. Install **Tailscale** and sign in to the same tailnet.
2. Install **Windows App** from the App Store (`id714464092`) or Google Play (`com.microsoft.rdc.androidx`).
3. Add the PC using its **full MagicDNS hostname** (`<pc>.<tailnet>.ts.net`) or `100.x.y.z` Tailscale IP — never a bare short name `<pc>`. Leave credentials set to ask every time.
4. Accept the PC's certificate on first connection. Stop and inspect the PC if Windows App ever reports a certificate change later.

### 3. Connecting and troubleshooting

1. Enable Tailscale on the phone, open Windows App, tap the PC, and enter your Windows password.
2. Connecting locks the physical PC monitor and takes over the desktop session; signing in locally at the PC ends the phone session.

If connection fails, verify: the PC is awake and signed in (or Unattended mode is enabled), Tailscale is active on both devices, the target uses the full `.ts.net` name or `100.` IP, the step 1.3 firewall filters still match the Tailscale adapter, and Windows Hello-only sign-in is off.

### Other tools

#### Chrome Remote Desktop

Use on Windows Home or without Tailscale: set up at <https://remotedesktop.google.com/access> with Google 2-Step Verification and a PIN. Runs as a system service and works before local sign-in after a reboot.

#### Not covered

- **RustDesk** (`rustdesk://` server-switch vulnerability CVE-2026-30797 and password-bearing links).
- **AnyDesk, TeamViewer, Parsec, Phone Link, and browser RDP gateways** (extra third-party accounts/relays).
- **Wake-on-LAN** (requires an always-on LAN relay).

## Checking a link

The legacy Android link-launcher companion (`cuw.companion`) validates saved links offline against shared fixtures before handing them to Windows App. It accepts only:

- `rdp://full%20address=s:<pc>.<tailnet>.ts.net[:port]` (or a `100.` Tailscale IPv4 address);
- `https://remotedesktop.google.com/access`.

Links containing usernames, passwords, gateways, extra RDP parameters, short hostnames, non-Tailscale IPs, or other URI schemes are rejected (exit `0` accepted, `1` refused).

## The phone button

Alongside the main Orbis Android app (`com.fleetwatch.app`), the repository includes a separate offline single-button **Remote into desktop** companion (`cuw.companion`). Build instructions for both APKs are in [android/README.md](../android/README.md).

- It stores the validated `rdp://` link on the phone only, declares no internet permission, sets `FLAG_SECURE` so screenshots and Recents stay blank, and hands the URI solely to Windows App.
- After the first tap that reaches Windows App, the app asks once: "Did Windows App open your PC?" After **No**, the button opens Windows App directly without a link and reminds you to tap the saved PC entry there.
- The phone won't show the PC's status (on, locked, or ready).

### On iPhone

The [iOS companion](../ios/FleetWatchApp/) displays the Orbis web dashboard in a SwiftUI `WKWebView` over local/tailnet networking and has no **Remote into desktop** button; open Windows App directly for full-screen RDP. See the [iOS guide](../ios/README.md) for signing and installation. [FWDashboardSample.swift](../ios/FWDashboardSample.swift) is a separate offline SwiftUI sample with fixed rows.

## If you lose your phone

1. Remove the phone under **Machines** in the Tailscale admin console so it can no longer reach your tailnet.
2. Revoke the phone's paired Orbis device session and any push alert registration under **System** (`POST /v1/pairing/disconnect`, `POST /v1/push/unregister`), or reset auth (`fleet-watch auth --help`) to revoke all browser/device sessions.
3. If a Windows password was ever saved in Windows App, rotate the Windows password immediately.
