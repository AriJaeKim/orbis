# Fleet Watch iOS Companion (`ios/FleetWatchApp/`)

`ios/FleetWatchApp/` is a minimal, open-source SwiftUI `WKWebView` companion app (iOS 16+, bundle ID `com.fleetwatch.ios`) that mirrors `android/fw-app/`. It renders an edge-to-edge dark (`#131314`) web canvas for your Fleet Watch server over HTTPS (Tailscale or local network) and consolidates **Server URL**, **Reload Page**, and **Check Updates** inside a native **Settings** sheet.

> Note: `ios/FWDashboardSample.swift` remains as a standalone static SwiftUI sample view tied to `tests/fixtures/phone_sample_rows.json`. The release zip omits `ios/`; build from a source checkout on macOS.

## Prebuilt Unsigned IPA (No Xcode Required for AltStore / SideStore)

- **Latest Stable:** [Orbis-ios-unsigned.ipa](https://github.com/AriJaeKim/orbis/releases/latest/download/Orbis-ios-unsigned.ipa) ([SHA256](https://github.com/AriJaeKim/orbis/releases/latest/download/Orbis-ios-unsigned.ipa.sha256))
- **Rolling Preview (`main`):** [Orbis-ios-unsigned-preview.ipa](https://github.com/AriJaeKim/orbis/releases/download/preview/Orbis-ios-unsigned-preview.ipa) ([SHA256](https://github.com/AriJaeKim/orbis/releases/download/preview/Orbis-ios-unsigned-preview.ipa.sha256))

Download the `.ipa` on your iPhone or Mac and sign/install it with AltStore, SideStore, Sideloadly, or Xcode.

## Build & Sideload in 3 Steps

1. **Generate the Xcode project**
   Install [XcodeGen](https://github.com/yonaskolb/XcodeGen) on macOS (`brew install xcodegen`), then generate `FleetWatchApp.xcodeproj`:
   ```bash
   cd ios/FleetWatchApp
   xcodegen generate
   ```

2. **Sign and run from Xcode**
   Open `ios/FleetWatchApp/FleetWatchApp.xcodeproj` in Xcode 15+, choose your Apple ID / Personal Team under **Signing & Capabilities** (no paid developer account required for personal sideloading), select your connected iPhone or iPad, and press **Run (`Cmd+R`)**.

3. **Trust & connect**
   If prompted on iOS, enable **Developer Mode** and trust your certificate under **Settings > General > VPN & Device Management**. Turn on Tailscale (or join your local network), launch **Fleet Watch**, and save your `https://fleet-watch.example:8444` Server URL in **Settings**.
