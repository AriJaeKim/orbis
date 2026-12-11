# Android phone test packet

This packet covers the **offline default** Fleet Watch Android companion build. The app does not connect to a usage source; the sample dashboard and live phone/tailnet pairing are not part of this test. No phone test has been run yet.

## Test artifact

- Test APK: build it from the root of a clean source checkout with `python3 android/build_apk.py` (see `android/README.md` for the SDK and JDK it needs). The APK is written to `android/build/cuw-companion-<version>.apk`.
- APK SHA-256: the build prints the APK's SHA-256. Record it with the source revision (`git rev-parse HEAD`), the build-tools version and the `apksigner verify` output (with its certificate digest) for that exact APK.
- Android minimum API 26 and target API 35.
- Use an isolated debug-signed test artifact. Android will refuse to update an existing FW app signed with another key. **Do not uninstall an existing app to make it fit:** uninstalling removes its locally saved link. Record the conflict and stop.

## Offline device acceptance

1. Record the phone model, Android version, date, and whether FW is already installed. Confirm the APK's SHA-256 matches the value recorded at build time before transferring it to the phone. If identity cannot be established, stop.
2. If no conflicting FW installation exists, transfer the APK over a route you trust (for example USB or `adb install`) and open it in Files to install. Android may ask to allow installs for that app; restore the previous setting afterward. If Android blocks installation, record the message rather than bypassing it.
3. Open FW. Check that “Usage at a glance” says no usage source is connected, Claude and Codex readings and resets are unknown, and the account note says totals are not combined. No synthetic sample cards or sample percentages should appear.
4. Check that **Remote into desktop** is visible and reachable, but do not tap it, open Windows App or store links, enter a host, or save a link during this offline test.
5. Scroll and inspect readability in the phone's current layout. If convenient, rotate, background and resume, and close and reopen the app; confirm the unknown states persist and no text or button is clipped. Note what was actually tested. Accessibility or alternate display configurations not exercised are NOT RUN.
6. Record PASS, FAIL, or NOT RUN for installation, default content, layout and lifecycle, with the observed text or error. Do not include hostnames, credentials or personal usage readings. The app sets `FLAG_SECURE`, so screenshots and Recents previews are intentionally blocked; do not work around that control.

This is an offline manual test only. It does not verify real usage readings, pairing, networking, remote access, iOS, or future compatibility.
