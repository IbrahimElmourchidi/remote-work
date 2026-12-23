# Remote Work

Control your computer from your phone or tablet: see the screen or just one program,
touch to control, type (including voice dictation), hear the computer and use the
phone as its microphone, at home or from anywhere.

It is made for giving the computer a long task and leaving: stop the picture, and get a
message when the task is done. Waiting for messages uses almost no data.

| | Linux | Windows | macOS |
|---|---|---|---|
| Screen, mouse, keyboard, messages, access from anywhere | yes (X11) | yes | yes |
| Computer sound on the phone | yes | yes | yes, macOS 14.6 or newer |
| Phone as microphone | yes | with [VB-Cable](https://vb-audio.com/Cable/) | with [BlackHole 2ch](https://existential.audio/blackhole/) |

Developed and tested on Linux and Android. The Windows and macOS programs are built
automatically, but nobody has tried them on a real machine yet: expect problems,
and please report them.

Windows and macOS let only a driver add a microphone, so there the phone needs a free
virtual cable. After installing it, choose "CABLE Output" (Windows) or "BlackHole 2ch"
(macOS) as the microphone in your apps. On Linux this happens by itself.

## Install

Download from [Releases](../../releases), or from the latest run in
[Actions](../../actions) (needs a GitHub login):

- **Linux** (Ubuntu 24.04, Debian 13 or newer): unpack
  `remote-work-linux-x64.tar.gz` and run `./remote-work`.
- **Windows**: unpack `remote-work-windows-x64.zip` and open `Remote Work.exe`.
  The program is not signed, so SmartScreen warns: More info → Run anyway.
- **macOS** (14.2 or newer): unpack `remote-work-macos-universal.zip`. The app is not
  notarized: after the first try, allow it in System Settings → Privacy & Security. Then
  allow Remote Work under Screen Recording and Accessibility.
- **Android**: install `remote-work-android.apk`.

Open the program on the computer and scan its QR code with the phone app (or tap
the computer under "Nearby" and enter the PIN). The phone stores a token, so
later it connects with one tap.

## Access from anywhere

Two services can carry the connection. Neither needs a domain name or router setup.

| | [ngrok](https://ngrok.com) (recommended) | [Cloudflare quick tunnel](https://developers.cloudflare.com/cloudflare-one/networks/connectors/cloudflare-tunnel/do-more-with-tunnels/trycloudflare/) |
|---|---|---|
| Account | free | none |
| Address | always the same | a new one every time the program starts |
| Data | 1 GB a month on the free plan | no limit mentioned in its documentation |
| Meant for | daily use | testing, with no guarantee that it stays up |

**ngrok**

1. In the Remote Work window, under "Access from anywhere", tick the box. The program
   downloads ngrok by itself; no terminal and no admin password needed.
2. Create a free ngrok account and paste your
   [authtoken](https://dashboard.ngrok.com/get-started/your-authtoken). This is needed once.
3. Connect the phone once at home (or scan the QR code again). It learns the
   address, and from then on tries the local network first and the internet second.

**Cloudflare**

1. Under "Access from anywhere", choose Cloudflare and tick the box. The program
   downloads cloudflared by itself.
2. Wait until it says "Online". Cloudflare can take minutes to publish a new address, and
   sometimes does not publish it at all; the program checks this before it says so.
3. Connect the phone once at home. Do this again whenever the program was restarted,
   because the address is new; until then the phone can't find the computer from outside.

Without a window: `NGROK_AUTHTOKEN=… remote-work --headless --remote`, or
`remote-work --headless --remote=cloudflare`.

When a connection drops, the phone reconnects by itself for about a minute.

## Saving data

ngrok's free plan stops at 1 GB of data a month (December 2026; see
[its limits](https://ngrok.com/docs/pricing-limits/free-plan-limits)), so over the internet
the app starts with everything that saves data:

- **Quality "Saver"**: at most 0.1 GB an hour, however much moves on the screen. When
  there is more to show, it sends fewer pictures. Text stays readable.
- **No computer sound** until you turn it on: it takes 0.7 GB an hour while something plays.
- **Pause** (the first button) stops picture and sound; messages still arrive. This also
  happens by itself after 3 minutes without a touch, and one minute after leaving the
  app the connection is closed.
- Only the parts of the screen that change are sent, as WebP. Showing one program
  instead of the screen leaves out everything that moves elsewhere.

Measured on a 1600×900 screen:

| On the screen | Saver | Balanced |
|---|---|---|
| Paused, or waiting for messages | almost nothing | almost nothing |
| Nothing changes | 0.002 GB/hour | 0.002 GB/hour |
| Moving the mouse | 0.003 GB/hour | 0.004 GB/hour |
| Typing | 0.007 GB/hour | 0.02 GB/hour |
| A terminal printing 3 lines a second, scrolling code every 5 s | 0.1 GB/hour (limit) | 0.25 GB/hour |
| A video in a window, a fifth of the screen | 0.1 GB/hour (limit) | 0.8 GB/hour |

Balanced and Sharp have no limit: a full-screen video can use several GB an hour. On the
local network the app starts with Balanced and sound.

## Security

Only the phone connection is exposed, never the local tools. New
phones can't pair over the internet with the PIN, only with the one-time key inside
the QR code. Traffic is encrypted between the phone and ngrok or Cloudflare, and between
them and the computer, but the service itself could read it. On the local network it is not
encrypted.

### See what was used

The computer counts the real bytes of every connection. See them live in the
Remote Work window, on the phone (top left: download, upload, estimate per hour),
or in a terminal:

```bash
rw usage
```

Finished sessions and monthly totals are kept in `usage.json`, next to the settings.
TCP/IP and TLS overhead, a few percent, is not included.

## Show one program

The screen button in the app lists the open programs. Choose one to see only its window,
or go back to the whole screen. Clicks and typing go to that window even when others cover
it, because it is brought to the front first. A minimized program has no picture until
you open it on the computer. The phone remembers the choice for each computer.

## Messages from scripts and AI agents

The `rw` command sends a message to the phone. It works in every terminal; if it does
not, the Remote Work window shows a button that installs it.

```bash
rw notify "Build done" "All 212 tests passed"   # title, then text
rw run -- cargo test                            # runs it, then says how it ended and how long it took
rw run --name "Nightly backup" -- ./backup.sh
```

Any program or AI agent that can run a command can use it. For example, put this in the
instructions of your agent (`CLAUDE.md`, `AGENTS.md`, …):

```
When you finish a task, or need an answer from me, run:
rw notify "<what happened, in a few words>" "<details in one or two sentences>"
```

Messages arrive while the app is closed, after the phone restarts, and those sent while
the phone was offline come later. Only "Force stop" in Android's settings ends this, until
the app is opened again. Some phone makers also stop apps to save battery: allow Remote
Work to run in the background if messages come late.

## Code

```
crates/protocol   wire protocol shared by agent and app (JSON + binary over WebSocket)
crates/agent      desktop agent (Rust): screen capture, input injection, pairing, mDNS, tunnels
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

Phones can update from one APK to the next only while all are signed with the same key.
The builds here take it from the repository secrets `ANDROID_KEYSTORE_BASE64` and
`ANDROID_KEYSTORE_PASSWORD`. Keep a backup of the key: it can't be replaced. For a
fork, create your own:

```bash
keytool -genkeypair -keystore release.jks -alias release -keyalg RSA -keysize 4096 -validity 10000
base64 -w0 release.jks | gh secret set ANDROID_KEYSTORE_BASE64
gh secret set ANDROID_KEYSTORE_PASSWORD
```
