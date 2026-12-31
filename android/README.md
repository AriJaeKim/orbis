# Orbis for Android

## Native phone app

[Orbis](fw-app/) (`com.fleetwatch.app`) opens your private dashboard in a WebView and supports bubbles on compatible devices.

The [release workflow](../.github/workflows/release.yml) copies the same unsigned APK to `Orbis-android.apk` and `fleet-watch.apk`. The preview is `Orbis-android-preview.apk`. Verify the download against the matching checksum list, then sign it before installation. Android cannot install an unsigned APK, even with `adb install`.

Build the unsigned APK from the repository root with Python 3.12, `JAVA_HOME` pointing to JDK 17 and `ANDROID_SDK_ROOT` pointing to an SDK with platform 35 and build-tools 35.0.0.

```bash
python3 -I -B -X utf8 android/fw-app/build_fw_apk.py --unsigned
```

The output is `android/fw-app/build/fleet-watch-<version>-unsigned.apk`. The version comes from the repository root `VERSION` file.

The build packs `web/index.html` and `web/assets/` into the APK as `assets/web-shell/`, with a manifest of content hashes. When the dashboard page loads, the app compares it with `/assets/manifest.json` from the saved server and loads a file from the APK only when both hashes are equal. Other files and all `/v1/` requests use the network. Page bubbles always use the network. Rebuild the APK from the source your daemon runs to get the most matches.

The [test suite](../tests/test_fw_android_app.py) runs Java and Node checks from [fw-app/test/](fw-app/test/) and [tests/fw_android/](../tests/fw_android/). With a complete SDK and JDK it also builds test APKs.

```bash
python3 -I -B -X utf8 -m unittest discover -s tests -p "test_fw_android_app.py" -v
python3 -I -B -X utf8 -m unittest discover -s tests -p "test_android_web_shell.py" -v
```

## Legacy companion

**FW** (`cuw.companion`) opens your PC in Windows App over Tailscale. Follow [docs/REMOTE.md](../docs/REMOTE.md) to set up the PC and phone. The rest of this guide applies only to this companion.

### What the companion does

- **One button.** Tap it and Windows App opens your PC, using the PC's link.
- **The link.** You type the PC's full Tailscale name (`<pc>.<tailnet>.ts.net`) or its `100.` address. The app
  makes the link from it: `rdp://full%20address=s:<pc>.<tailnet>.ts.net:3389`. You can also paste a full `rdp://`
  link. Spaces, tabs and line breaks around what you type are dropped; nothing else is.
- **Link validation.** The app applies the same rules as [the test validator](../tests/support/remote_desk.py)
  ([docs/REMOTE.md](../docs/REMOTE.md#checking-a-link)) before it saves a link, and again on every tap. A link
  that fails is not saved or opened, and the app says why. It takes only `rdp://` links; open Chrome Remote Desktop
  from its own app.
- **If Windows App doesn't open the link,** the app says "Open Windows App and tap your PC", with a button. The
  button opens Windows App, or Google Play when Windows App isn't installed. When you come back after a tap, it
  says "If Windows App didn't open your PC, open Windows App and tap your PC there."
- **One question, once.** After the first tap that reaches Windows App, the app asks "Did Windows App open your
  PC?" and keeps the answer on the phone (in the link's private file, outside backups). **Yes** keeps the tap as
  it is. **No** makes the button open Windows App itself, with no link and no `rdp://`, and say "Open Windows App
  and tap your PC."; that works with no link saved. Leaving the question unanswered is never taken as Yes: it is
  asked again after the next tap that reaches Windows App, and a tap that doesn't takes it away, so a **No** never
  answers a tap that went nowhere. The button is never turned off.
- **A self-test at launch.** Android's regular expressions are not the desktop's, so each launch runs the link
  check over the 70 cases of `tests/fixtures/remote_links.json`, built into the app, in the background. If any
  answer differs from the PC's, a note says so; the button keeps working.
- **About.** The bottom line shows the link rules number (`LinkCheck.RULES`, the same as `remote_desk.RULES`).
- **No screenshots.** Every screen sets `FLAG_SECURE`, so screenshots, screen recording and the Recents preview
  stay blank.

### What it never does

- It never shows the PC's status. It doesn't know if the PC is on, locked or ready, and never says so.
- It asks for no permissions at all, not even internet, so it can't send anything over the network.
- The link stays on this phone, in the app's private storage. Fleet Watch never logs it, backs it up, moves it to a new
  phone or sends it. Each tap hands it to Windows App only. Android's own system log may note the link Windows App
  was opened with; other apps can't read that log. Removing the app removes the link.
- It never stores a Windows password or a user name. Windows App asks for them.

### Building it (WSL or Linux)

For a synthetic dashboard preview, add `--sample` to the build command. It uses
sample-specific APK filenames and prints a warning; do not distribute that build.
Normal builds do not show sample readings.

Build from a source checkout. The old `build_zip.py` packaging script and its `SKIP_DIRS` list are gone. The companion build uses `tests/generate_link_fixtures.py` and `tests/fixtures/remote_links.json` for the self-test.

You need a JDK 11 or newer and the Android SDK with `build-tools/35.0.0` and `platforms/android-35`. There is no
Gradle, and the build downloads nothing.

```bash
export JAVA_HOME=$HOME/android/jdk           # your JDK
export ANDROID_SDK_ROOT=$HOME/android/sdk    # your Android SDK
python3 android/build_apk.py
```

`--sdk`, `--java-home`, `--build-tools` and `--platform` set the same things on the command line. The APK is
`android/build/cuw-companion-0.1.0.apk`. The build prints its size and SHA256.

The app is signed with the standard Android debug key, `~/.android/debug.keystore`. If you don't have one, the
build makes it with the JDK's `keytool`. It works on macOS too. On Windows it uses the tools' `.exe` and `.bat`
files.

#### Unsigned builds (your own release key)

```bash
python3 android/build_apk.py --unsigned
```

This stops after `zipalign` and writes `android/build/cuw-companion-0.1.0-unsigned.apk`. It leaves any signed APK untouched and skips the keystore. Before installing, sign the output with your own key. From `android/build/`, run the following command with `KEYSTORE` set to your keystore path.

```bash
apksigner sign --ks "$KEYSTORE" --out cuw-companion-0.1.0.apk cuw-companion-0.1.0-unsigned.apk
```

Keep the key outside repositories and synced folders, with an offline backup.

### Installing the signed companion

1. Copy the signed APK to the phone, for example by USB or to your own cloud drive.
2. Open the APK in the phone's Files app, or in your cloud drive's app.
3. Android asks to allow **Install unknown apps** for that app (Settings > Apps > Special app access > Install
   unknown apps). Allow it, go back, and tap **Install**.
4. Turn **Install unknown apps** off again afterwards.

If Google Play Protect offers to scan the APK, review the result before installing.

### First run

1. Turn on Tailscale on the phone.
2. Open **FW** and tap **Remote into desktop**. With no link set, the app asks for one.
3. Type the PC's full Tailscale name or its `100.` address, and tap **Save**. The Tailscale app shows both.
4. Tap **Remote into desktop**. Windows App opens the PC; type your Windows password. If Windows App opens
   without your PC, tap your PC there.

**Change your PC's link** on the main screen sets a new link or removes it.

### Updates

Use the same signing key for updates. For debug builds, keep the original `~/.android/debug.keystore`. Switching keys requires uninstalling the old app first, which removes the saved link.

### Companion tests

```bash
python3 -I -B -X utf8 -m unittest discover -s tests -p "test_android_*.py" -v
```

`tests/test_android_linkcheck.py` compiles the app's link check and runs it over every case in
`tests/fixtures/remote_links.json`, comparing it with `tests/support/remote_desk.py`. It needs a JDK and skips without one.
`tests/test_android_static.py` checks the manifest, the code and the files, with no JDK or SDK.
`tests/test_android_launch_choice.py` runs `LaunchChoice` (the tap and the one-time question) and `SelfTest` on a
desktop JDK through `tests/android/LaunchChoiceCli.java`; it skips without one. `tests/test_android_build.py` runs
`build_apk.py` with every tool mocked, signed and `--unsigned`, with no JDK or SDK.
`tests/test_android_build_smoke.py` builds an unsigned APK for real from a temporary copy of the sources; it runs
only when `ANDROID_SDK_ROOT` (or `ANDROID_HOME`) and a JDK 11 or newer are set, and skips otherwise.

#### Link validation contract

`remote_desk.RULES` and `LinkCheck.RULES` are both 1. Change them together when the validation contract changes.
`tests/test_android_rules_parity.py` checks constants, regex sources and every shared reason template against
Python's AST without a JDK. The JVM suite also checks the 70 fixtures and 5,000 distinct synthetic links with seed
`0x43555701`, comparing the complete `(ok, kind, reason)`. It covers escapes, malformed UTF-8, Unicode, lengths,
ports, names and IP boundaries. A missing JDK skips the JVM suite and is not proof of parity.

```bash
python3 -I -B -X utf8 -m unittest discover -s tests -p test_android_rules_parity.py -v
python3 -I -B -X utf8 -m unittest discover -s tests -p test_android_linkcheck.py -v
```

To generate the self-test fixtures separately from the APK build, run this from the repository root.

```bash
python3 -B tests/generate_link_fixtures.py --out android/build/generated/LinkFixtures.java
```

The builder generates `cuw.companion.LinkFixtures` under `android/build/obj/gen/` before `javac`. Each row contains a link, the expected result, kind and reason. The JVM tests and the launch self-test use the same cases. `LinkCheck.validate` checks both link types. `checkForApp` accepts only Remote Desktop links.
