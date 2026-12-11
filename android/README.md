# Fleet Watch phone app (Android, v0)

A small Android app with one big **Remote into desktop** button. It opens your PC in Windows App, over Tailscale.
Set up the PC and the phone first: [docs/REMOTE.md](../docs/REMOTE.md). There is no iPhone version.

## What v0 does

- **One button.** Tap it and Windows App opens your PC, using the PC's link.
- **The link.** You type the PC's full Tailscale name (`<pc>.<tailnet>.ts.net`) or its `100.` address. The app
  makes the link from it: `rdp://full%20address=s:<pc>.<tailnet>.ts.net:3389`. You can also paste a full `rdp://`
  link. Spaces, tabs and line breaks around what you type are dropped; nothing else is.
- **The same check as the PC.** The app runs the check from `remote_desk.py check`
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

## What it never does

- It never shows the PC's status. It doesn't know if the PC is on, locked or ready, and never says so.
- It asks for no permissions at all, not even internet, so it can't send anything over the network.
- The link stays on this phone, in the app's private storage. Fleet Watch never logs it, backs it up, moves it to a new
  phone or sends it. Each tap hands it to Windows App only. Android's own system log may note the link Windows App
  was opened with; other apps can't read that log. Removing the app removes the link.
- It never stores a Windows password or a user name. Windows App asks for them.

## Building it (WSL or Linux)

For a synthetic dashboard preview, add `--sample` to the build command. It uses
sample-specific APK filenames and prints a warning; do not distribute that build.
Normal builds do not show sample readings.

The app's source is in the Fleet Watch source repository only. The release zip leaves out `android/` (it
is in `build_zip.py`'s `SKIP_DIRS`) and Fleet Watch's updater never ships an APK, so build from a source checkout. The
build reads `tests/generate_link_fixtures.py` and `tests/fixtures/remote_links.json` from it for the self-test.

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

### Unsigned builds (your own release key)

```bash
python3 android/build_apk.py --unsigned
```

This stops after `zipalign` and writes `android/build/cuw-companion-0.1.0-unsigned.apk`. It never looks for
`keytool` or `apksigner` and never reads or makes a keystore, so an agent can build it. Android installs no
unsigned APK: sign it yourself, in your own terminal, with your own release key, for example
`apksigner sign --ks <your keystore> --out cuw-companion-0.1.0.apk cuw-companion-0.1.0-unsigned.apk`. Keep that
key outside every repository and synced folder, with an offline backup: Android refuses an update signed with any
other key, so losing it means uninstalling (which removes the link) and setting the app up again. A signed APK from
an earlier build is left as it is.

## Installing it on the phone

1. Copy the APK to the phone, for example by USB or to your own cloud drive.
2. Open the APK in the phone's Files app, or in your cloud drive's app.
3. Android asks to allow **Install unknown apps** for that app (Settings > Apps > Special app access > Install
   unknown apps). Allow it, go back, and tap **Install**.
4. Turn **Install unknown apps** off again afterwards.

Google Play Protect may warn that it doesn't know the app. That is because you built it yourself. Tap **Scan app**
or **Install without scanning** (on some phones, **More details > Install anyway**). The APK holds no link, so a
scan sends nothing private.

## First run

1. Turn on Tailscale on the phone.
2. Open **FW** and tap **Remote into desktop**. With no link set, the app asks for one.
3. Type the PC's full Tailscale name or its `100.` address, and tap **Save**. The Tailscale app shows both.
4. Tap **Remote into desktop**. Windows App opens the PC; type your Windows password. If Windows App opens
   without your PC, tap your PC there.

**Change your PC's link** on the main screen sets a new link or removes it.

## Updates

- A new APK installs over the old one only if it is signed with the same debug key. That means you build it on
  the same machine, with the same `~/.android/debug.keystore`.
- Built anywhere else, Android refuses the update. Uninstall the app first, then install the new APK. Uninstalling
  removes the saved link, so set it again.

## Tests

```bash
python3 -I -B -X utf8 -m unittest discover -s tests -p "test_android_*.py" -v
```

`tests/test_android_linkcheck.py` compiles the app's link check and runs it over every case in
`tests/fixtures/remote_links.json`, comparing it with `remote_desk.py`. It needs a JDK and skips without one.
`tests/test_android_static.py` checks the manifest, the code and the files, with no JDK or SDK.
`tests/test_android_launch_choice.py` runs `LaunchChoice` (the tap and the one-time question) and `SelfTest` on a
desktop JDK through `tests/android/LaunchChoiceCli.java`; it skips without one. `tests/test_android_build.py` runs
`build_apk.py` with every tool mocked, signed and `--unsigned`, with no JDK or SDK.
`tests/test_android_build_smoke.py` builds an unsigned APK for real from a temporary copy of the sources; it runs
only when `ANDROID_SDK_ROOT` (or `ANDROID_HOME`) and a JDK 11 or newer are set, and skips otherwise.

### Link validation contract (R3a)

`remote_desk.RULES` and `LinkCheck.RULES` are both 1. Change them together when the validation contract changes.
`tests/test_android_rules_parity.py` checks constants, regex sources and every shared reason template against
Python's AST without a JDK. The JVM suite also checks the 70 fixtures and 5,000 distinct synthetic links with seed
`0x43555701`, comparing the complete `(ok, kind, reason)`. It covers escapes, malformed UTF-8, Unicode, lengths,
ports, names and IP boundaries. A missing JDK skips the JVM suite and is not proof of parity.

```bash
python3 -I -B -X utf8 -m unittest discover -s tests -p test_android_rules_parity.py -v
python3 -I -B -X utf8 -m unittest discover -s tests -p test_android_linkcheck.py -v
```

In a source checkout, R3b can generate its on-device fixture input before Java compilation:

```bash
python3 -B tests/generate_link_fixtures.py --out android/build/generated/LinkFixtures.java
```

The developer-only generator is excluded from release archives. It also exposes `generate(out)` and returns the output path. It reads only the repository
fixture and validator. The generated `cuw.companion.LinkFixtures` has `RULES` and `String[][] CASES`; each row holds
`link`, `ok` (`"1"` or `"0"`), nullable `kind`, and the exact `reason`. These are `LinkCheck.validate` results;
`checkForApp` deliberately refuses CRD links. The JVM tests compile and execute this generated input. Wiring the
generator into APK builds and showing the on-device self-test result are R3b's: `build_apk.py` writes it to
`android/build/obj/gen/` before `javac`, and `MainActivity` runs `SelfTest` over it at launch.
