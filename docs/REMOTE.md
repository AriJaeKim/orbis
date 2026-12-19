# Remote desktop: reaching this PC from your phone

This guide sets up a phone so it can show and control this Windows PC's whole screen. It uses three free tools:

- **Tailscale** (on the PC and the phone) makes a private network between your own devices. Nothing is opened to
  the internet.
- **Remote Desktop**, built into Windows, is the host on the PC.
- **Windows App**, Microsoft's Remote Desktop app, is the viewer on the phone.

The screen and the keyboard never travel through Orbis. The phone talks to the PC directly, over
Tailscale.

**What this version of Orbis does: a link check, a connect alert and an Android phone button** (see
[Checking a link](#checking-a-link), [The connect alert](#the-connect-alert) and
[The phone button](#the-phone-button)). Everything else below is setup you do yourself, and it works without
Orbis.

## What Orbis never does

- It never changes the firewall, Remote Desktop, power, sign-in or Tailscale settings. You run every command in
  this guide yourself.
- It never opens a port, starts a service or installs anything for remote access.
- It never stores or sends a Windows password or a user name.
- It never sends a remote-desktop link over the network. The phone app keeps its link on the phone and hands it
  only to Windows App (see [The phone button](#the-phone-button)).

## What you need

- **Windows 10 or 11 Pro, Enterprise or Education** on the PC. Windows Home can't host Remote Desktop; use
  [Chrome Remote Desktop](#chrome-remote-desktop) instead.
- An iPhone or an Android phone.
- One Tailscale account for both devices, with two-factor sign-in turned on.

## 1. Set up the PC (once)

1. **Tailscale.** Install it from <https://tailscale.com/download> and sign in. Then:
   - Turn on two-factor for the account you sign in to Tailscale with. That account is what protects the private
     network.
   - Optional: in the Tailscale admin console, turn off key expiry for this PC. Otherwise it drops off the
     network when its key expires (every 180 days by default) until you sign in to Tailscale again.
   - Leave **Run Unattended** off (Tailscale tray icon > Preferences). The PC is then reachable only while you are
     signed in at it. A locked screen still counts as signed in. After a restart, nobody can connect until you
     sign in at the PC. Turn it on only if you need to reach the PC after a restart.
2. **Turn on Remote Desktop.** Settings > System > Remote Desktop, then turn it on. Windows asks for admin
   approval. Keep **Require devices to use Network Level Authentication to connect** on.
3. **Limit the firewall to Tailscale.** When Remote Desktop is turned on, Windows' rules for it accept connections
   from any address. In an admin PowerShell (Start, type PowerShell, then Run as administrator):

   ```powershell
   Set-NetFirewallRule -Name RemoteDesktop-UserMode-In-TCP,RemoteDesktop-UserMode-In-UDP `
     -InterfaceAlias Tailscale -RemoteAddress 100.64.0.0/10,fd7a:115c:a1e0::/48
   Disable-NetFirewallRule -Name RemoteDesktop-Shadow-In-TCP,RemoteDesktop-In-TCP-WSS
   ```

   - The rule names don't depend on the Windows language.
   - Both limits matter. 100.64.0.0/10 is Tailscale's address range, but other networks use it too, for example
     some mobile and home internet providers. The `-InterfaceAlias Tailscale` part accepts only connections that
     arrive through Tailscale's own adapter, which is usually named `Tailscale`. Run `Get-NetAdapter` to see
     the name on your PC, and use that if it differs.
   - The second line keeps two rules off that this setup doesn't use: session shadowing and the websocket port
     3392.
   - Never forward port 3389 on your router.
   - To check the result, run this. Run it again after a large Windows update, or after you turn Remote Desktop
     off and on:

     ```powershell
     Get-NetFirewallRule -Name RemoteDesktop-* | Format-Table Name, Enabled, Profile
     Get-NetFirewallRule -Name RemoteDesktop-UserMode-In-TCP | Get-NetFirewallAddressFilter
     Get-NetFirewallRule -Name RemoteDesktop-UserMode-In-TCP | Get-NetFirewallInterfaceFilter
     ```

4. **Sign-in with a password.** Remote Desktop needs your Windows account password; a PIN or a face won't do.
   - Check Settings > Accounts > Sign-in options for **For improved security, only allow Windows Hello sign-in
     for Microsoft accounts on this device**. If it is on, turn it off.
   - Sign in once with the password.
5. **Stay awake while plugged in.** A sleeping PC can't be reached, and Remote Desktop can't wake it. Go to
   Settings > System > Power (Power & battery on a laptop) > Screen, sleep & hibernate timeouts. Set **When
   plugged in, put my device to sleep after** to **Never**. The screen may still turn off and lock; that's fine.
6. **Optional:** a Tailscale access rule that lets only your phone reach this PC on port 3389. It goes in the
   admin console, under Access controls.

## 2. Set up the phone (once)

1. **Tailscale.** Install it and sign in with the same account. It has to be on whenever you connect.
2. **Windows App.** Install it from the App Store (id714464092) or Google Play (`com.microsoft.rdc.androidx`).
3. **Add the PC:**
   - For the PC name, use the PC's **full Tailscale name**, `<pc>.<tailnet>.ts.net`, or its Tailscale address,
     which starts with `100.`. The Tailscale app shows both.
   - Don't use a short name like `<pc>`. On public Wi-Fi a short name can reach a different machine that pretends
     to be yours and collects the password.
   - Leave the user account on "ask every time", and don't save the password on the phone.
4. **First connection.** Windows App shows the PC's certificate; accept it. If it ever warns later that the
   certificate changed, stop and check the PC before you type the password.

## 3. Connecting

1. Turn on Tailscale on the phone.
2. Open Windows App and tap the PC.
3. Type your Windows password.

- **If the PC is locked,** your session opens on the phone, and the PC's own screen stays locked.
- **Connecting takes over the session.** If you're signed in at the PC, it locks. If someone signs in at the PC
  while you're connected, your phone session ends.

### When it doesn't connect

- The PC is asleep, turned off, offline, or restarted with nobody signed in yet.
- Tailscale is off on the phone, or the Tailscale app doesn't list the PC as connected.
- The PC name isn't the full `.ts.net` name or the `100.` address.
- The firewall rules aren't what step 1.3 set, or the adapter name in them is wrong. Run the check there.
- Windows Hello-only sign-in is still on (step 1.4).

## Other tools

### Chrome Remote Desktop

Use it on Windows Home, or if you'd rather not use Tailscale.
- Set it up at <https://remotedesktop.google.com/access> on the PC, and use the Chrome Remote Desktop app on the
  phone.
- It is protected by your Google account's 2-step verification and a PIN.
- Unlike the setup above, it runs as a service, so it can reach the PC after a restart, before anyone signs in.

### Not covered

- **RustDesk.** It could show the Windows sign-in screen. But a known flaw (CVE-2026-30797) lets a `rustdesk://`
  link silently switch the app to someone else's server, and its links can carry a password.
- **AnyDesk, TeamViewer, Parsec, Phone Link and in-browser RDP gateways.** Each needs an account with another
  service or more setup, for one PC.
- **Waking a sleeping PC.** Wake-on-LAN needs a second device on the same home network that is always on.

## Checking a link

The Android companion validates a saved link offline before offering to open it in Windows App. Its self-test uses the shared link fixtures.

It accepts only these links:

- `rdp://full%20address=s:<pc>.<tailnet>.ts.net[:port]`, or the same link with a Tailscale `100.` address in place
  of the name;
- `https://remotedesktop.google.com/access`.

It refuses links with a user name, a password, a gateway, other settings, a short name, an address outside
Tailscale's range or any other scheme. Exit status 0 means accepted, 1 refused.

## The connect alert

Set `"remote_desktop": true` in `config.json`. The daemon then checks on each poll whether this PC's session is
an active Remote Desktop one. Each time one starts, it alerts "Remote desktop session started on this PC".

- The alert appears on the PC and, if you set up ntfy, on your phone.
- It names no PC, address or user, because anyone who guesses a public ntfy topic can read it.
- If the daemon starts while a remote session is already open, it alerts then too.
- The check runs once per poll (`interval_s`, 2 minutes by default), so a session shorter than that can be
  missed.
- `"remote_alert": false` keeps only the event line in `daemon/events.jsonl`, with no alert.
- The check only reads the session's state from Windows. It changes no setting, and the daemon records only
  `remote`, `local` or `unknown` and the start time in `status.json`.

## The phone button

A small Android app with one **Remote into desktop** button. You build it on your PC and install it yourself.
The mobile source is in the Fleet Watch source repository, not in the release zip.
Build instructions are in [android/README.md](../android/README.md).

- It opens Windows App with your PC's `rdp://` link. The link is stored only on the phone. Fleet Watch never logs, backs
  up or sends it, each tap hands it to Windows App only, and the app has no internet permission.
- It drops spaces and line breaks around what you type, then checks the link the same way the desktop link check
  does, before it saves it and on every tap.
- Whether Windows App opens `rdp://` links on each phone is not confirmed yet. If it doesn't, the app tells you to
  open Windows App and tap your PC, with a button that opens it. The hint also shows when you come back after a
  tap, in case Windows App opened without your PC.
- After the first tap that reaches Windows App, the app asks once: "Did Windows App open your PC?" The answer is
  kept on the phone only. After **No**, the button opens Windows App itself, with no link, and tells you to tap
  your PC there; that works even with no link saved.
- Screenshots and the Recents preview of the app stay blank.
- The phone won't show the PC's status (on, locked, ready) in the first version.

### On iPhone

The [iOS companion](../ios/FleetWatchApp/) displays the Orbis web dashboard in a SwiftUI web view.
It has no **Remote into desktop** button. To control your PC, open Windows App directly.
See the [iOS guide](../ios/README.md) for build and signing instructions.
[FWDashboardSample.swift](../ios/FWDashboardSample.swift) is a separate offline sample with fixed rows.

## If you lose your phone

1. Remove the phone in the Tailscale admin console, under Machines. Without Tailscale, the phone can't reach the
   PC at all.
2. If a Windows password was ever saved in Windows App, change it.
