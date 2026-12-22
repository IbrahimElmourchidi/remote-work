# Remote Work

Control your computer from your phone: see the screen, touch to control, type
(including voice dictation), hear the computer and use the phone as its
microphone, at home or from anywhere.

| | Linux | Windows | macOS |
|---|---|---|---|
| Screen, mouse, keyboard, messages, access from anywhere | yes (X11) | yes | yes |
| Computer sound on the phone | yes | not yet | not yet |
| Phone as microphone | yes | not yet | not yet |

Developed and tested on Linux and Android. The Windows and macOS builds are new and
still need testing on real machines.

## Install

Download from [Releases](../../releases), or from the latest run in
[Actions](../../actions) (needs a GitHub login):

- **Linux** (Ubuntu 24.04, Debian 13 or newer): unpack
  `remote-work-linux-x64.tar.gz` and run `./remote-work`.
- **Windows**: unpack `remote-work-windows-x64.zip` and open `Remote Work.exe`.
  The program is not signed, so SmartScreen warns: More info → Run anyway.
- **macOS**: unpack `remote-work-macos-universal.zip`. The app is not notarized:
  after the first try, allow it in System Settings → Privacy & Security. Then allow
  Remote Work under Screen Recording and Accessibility.
- **Android**: install `remote-work-android.apk`.

Open the program on the computer and scan its QR code with the phone app (or tap
the computer under "Nearby" and enter the PIN). The phone stores a token, so
later it connects with one tap.

## Access from anywhere

Uses [ngrok](https://ngrok.com). No domain name or router setup is needed: every
ngrok account, free ones included, comes with a fixed address.

1. [Install ngrok](https://ngrok.com/download) and create a free account.
2. In the Remote Work window, under "Access from anywhere", tick the box and
   paste your [authtoken](https://dashboard.ngrok.com/get-started/your-authtoken).
3. Connect the phone once at home (or scan the QR code again). It learns the
   address, and from then on tries the local network first and the internet second.

Without a window: `NGROK_AUTHTOKEN=… remote-work --headless --remote`.

**Data limits.** ngrok's free plan stops at 1 GB of data a month (December 2026;
see [its limits](https://ngrok.com/docs/pricing-limits/free-plan-limits)). A still
screen sends almost nothing; every change on it, including mouse movement, sends a
new picture. Measured on one desktop:

| Quality | One picture | 5 changes per second | 30 changes per second |
|---|---|---|---|
| Fast | 61 KB | 1.1 GB/hour | 6.6 GB/hour |
| Balanced | 112 KB | 2.0 GB/hour | 12 GB/hour |
| Sharp | 183 KB | 3.3 GB/hour | 20 GB/hour |

Computer sound adds 0.7 GB/hour while something is playing.

**Security.** Only the phone connection is exposed, never the local tools. New
phones can't pair over the internet with the PIN, only with the one-time key inside
the QR code. Traffic is encrypted between the phone and ngrok, and between ngrok
and the computer, but ngrok itself could read it. On the local network it is not
encrypted.

## Data usage

The computer counts the real bytes of every connection. See them live in the
Remote Work window, on the phone (top left: download, upload, estimate per hour),
or in a terminal:

```bash
rw usage
```

Finished sessions and monthly totals are kept in `usage.json`, next to the settings.
TCP/IP and TLS overhead, a few percent, is not included.

## Code

```
crates/protocol   wire protocol shared by agent and app (JSON + binary over WebSocket)
crates/agent      desktop agent (Rust): screen capture, input injection, pairing, mDNS, ngrok
mobile/           phone app (Flutter): saved computers, LAN discovery, QR pairing, remote view
```

```bash
cargo run --release -p agent          # opens the window; add `-- --headless` for a terminal
cd mobile && flutter run              # with the phone connected over USB
```

Linux build deps: `libpipewire-0.3-dev libclang-dev`.
The agent listens on TCP 47800 and uses mDNS (UDP 5353); allow both in a firewall.

## Gestures

| | Touch mode | Trackpad mode |
|---|---|---|
| Tap | click there | click at cursor |
| Drag | drag (left button) | move cursor |
| Long press | right click | then slide = drag |
| Two-finger slide | scroll | scroll |
| Two-finger tap | right click | right click |
| Pinch | zoom view | zoom view |

## Test against a live agent

```bash
AGENT_PIN=123456 flutter test test/live_agent_test.dart   # inside mobile/
```

## Releases

Every push builds all platforms; a version tag also prepares a draft release:

```bash
git tag v0.1.0 && git push origin v0.1.0
```

To let phones update from one APK to the next, sign them all with the same key.
Create it once and keep a backup, because it can't be replaced:

```bash
keytool -genkeypair -keystore release.jks -alias release -keyalg RSA -keysize 4096 -validity 10000
base64 -w0 release.jks | gh secret set ANDROID_KEYSTORE_BASE64
gh secret set ANDROID_KEYSTORE_PASSWORD
```
