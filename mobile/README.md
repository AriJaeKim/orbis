# Orbis Mobile

Orbis Mobile is a native Expo client for a running Orbis daemon. It displays provider quotas and machine load, opens daemon threads, sends prompts, and edits Standing Grants. The connection stays on the device in Android Keystore-backed storage or the iOS Keychain.

## Local development

Use Node.js 22.13 or later and npm. From the repository root:

```sh
cd mobile
npm ci
npm run typecheck
npm test
npm start
```

For an installed native build, use `npm run android` with Android Studio, the Android SDK and a JDK, or `npm run ios` with Xcode on macOS. Expo generates the native projects under `mobile/`. Run `npx expo prebuild --platform android` then `cd android` and `./gradlew assembleRelease` (Windows: `gradlew.bat assembleRelease`) to assemble locally. Configure your Android signing credentials for production distribution.

## Preview builds

With the EAS CLI available, sign in, link the app to your EAS project, and run these commands from `mobile/`:

```sh
eas build -p android --profile preview
eas build -p ios --profile preview
eas build -p ios --profile preview-device
```

The first command produces a standalone APK. The second targets an iOS simulator. The third uses internal iOS device distribution and requires registered devices and Apple signing credentials. Native HTTP settings apply to builds made from this app's configuration.

## Connect over Tailscale or LAN

1. Set up and run `fw-daemon` using the repository's [native setup guide](../docs/SETUP.md). Enable bearer authentication and keep your token private.
2. Join the daemon host and phone to the same tailnet. If the daemon listens on loopback, configure an HTTPS reverse proxy on the host, such as Tailscale Serve, using the daemon's actual listening port as the upstream. Keep the endpoint private to your tailnet and retain the Authorization header.
3. Open **Settings** in Orbis. Enter the HTTPS origin, including the port if required, and the daemon's bearer token. Choose **Test connection**, then **Save connection**. For a physical phone, `localhost` refers to the phone.
4. On a trusted private LAN or tailnet, **Allow private HTTP** also permits a literal RFC 1918 or Tailscale IPv4 address, or a literal IPv6 unique local address (`fc00::/7`, which includes Tailscale's) in brackets. HTTP has no TLS. Use HTTPS for remote hostnames. On iOS, allow local network access when using a LAN host.

Pull down to refresh Monitor, Console, or Fleet. A dash means a reading is missing or unavailable. After a prompt times out, refresh the thread before resending because the daemon may still be processing it. Standing Grants saves replace the daemon document. The app checks for edits before sending the update, and the daemon's current API has no conditional write.

Android enables cleartext traffic because hosts are user-configured at runtime.
The client accepts HTTP only on localhost, 127.0.0.1 or [::1], or with
explicit opt-in for private IPv4, carrier-grade NAT and IPv6 unique local
addresses. Other origins require HTTPS. Android backup and device transfer
exclude all app data. Appearance, the last open tab and drafts use local SQLite. Drafts, including uploaded file IDs, stay in the host cache
until cleared, queued, or removed with the host or an address change.
