# Remote Work

Control your computer from your phone or tablet, at home or from anywhere.

It is made for giving the computer a long task and leaving: get a message when the task
is done, and answer its questions from the notification. Waiting uses almost no data.

- **Screen**: all of it or just one program. Zoom in, and that part is sent in full
  detail, so small text is sharp. Type, dictate, hear the computer, be its microphone.
- **Terminal**: a real one, not a picture of one. It keeps running when you leave, and
  the same terminal can be opened on the computer with `rw term`.
- **Questions**: scripts and AI agents ask, you tap an answer in the notification.
  [Claude Code](#claude-code) can do this by itself while you are away.
- **Files and clipboard**: look at files, download them, send photos and files from any
  app's Share menu, copy on one side and paste on the other.
- **Power**: see how the computer is doing; lock it, send it to sleep, restart it, or
  wake it up.

| | Linux | Windows | macOS |
|---|---|---|---|
| Screen, mouse, keyboard, terminal, files, messages, access from anywhere | yes (X11) | yes | yes |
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
  allow Remote Work under Screen Recording and Accessibility. When a phone first plays the
  Mac's sound, the Mac asks on its own screen whether it may be recorded.
- **Android**: install `remote-work-android.apk`.
- **iPhone, iPad** (iOS 15 or newer): the app is not in the App Store, and iPhones only
  install apps signed for them. Sign `remote-work-ios-unsigned.ipa` with your own Apple ID
  and install it with [Sideloadly](https://sideloadly.io) or
  [AltStore](https://altstore.io); with a free Apple ID this has to be repeated every 7
  days. Messages and questions arrive while the app is open. So far it has been tested on
  a simulated iPhone only.

Open the program on the computer and scan its QR code with the phone app (or tap
the computer under "Nearby" and enter the PIN). The phone stores a token, so
later it connects with one tap.

Closing the window asks whether the program should keep running in the background. The
window can also make it start with the computer. `rw open` or starting it again brings the
window back.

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
- **Pause** (under More) stops picture and sound; messages still arrive. This also
  happens by itself after 3 minutes without a touch, and one minute after leaving the
  app the connection is closed.
- Only the parts of the screen that change are sent, as WebP. What only scrolled is not
  sent again: the phone moves it. Showing one program instead of the screen leaves out
  everything that moves elsewhere.
- **The terminal** instead of a picture of it: text is a tiny part of the data.

Measured on a 1600×900 screen, before scrolling was sent as movement (a terminal that
scrolls now takes about a fifth of what it did):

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
them and the computer, but the service itself could read it.

On the local network the connection is encrypted too. The computer makes its own
certificate, and the phone learns it from the QR code (or when it is paired with the PIN).
Later it talks to no other computer, even one with the same address. Phones with an older
version of the app still connect, without encryption.

A paired phone can do what you can do at the computer: control it, run commands, read and
write your files. Remove lost phones in the Remote Work window.

### See what was used

The computer counts the real bytes of every connection. See them live in the
Remote Work window, on the phone (top left: download, upload, estimate per hour),
or in a terminal:

```bash
rw usage
```

Finished sessions and monthly totals are kept in `usage.json`, next to the settings.
TCP/IP and TLS overhead, a few percent, is not included.

## Terminal

"Terminal" on the phone opens your shell on the computer. Leave it, lose the connection or
restart the app: what runs in it goes on, and the phone shows it again. On the computer:

```bash
rw term                 # a terminal you can continue on the phone
rw term claude          # a program in it
rw term --list
rw term --join 2        # continue one that the phone opened
```

Above the keyboard are the keys phones don't have; Ctrl and Alt stay on for the next key.
The pencil opens a normal text field: for dictation, Arabic, or a long prompt. "My commands"
keeps what you run often one tap away, and "Send a file or picture" uploads it and types its
path, which is how to show a screenshot to an AI agent. Pinch to change the text size.

## Files, clipboard, power

- **Files** shows the folders of the computer. Pictures and texts open right there;
  downloads go to the phone's Downloads and continue after a lost connection.
- **Share → Send to computer** in any Android app puts photos and files into the computer's
  Downloads, and text on its clipboard.
- **Copy from computer** takes what is selected there; **Paste to computer** types what was
  copied on the phone.
- **Power** shows processor, memory, disk and battery, and locks the computer, turns its
  screen off, sends it to sleep, restarts it or shuts it down. **Wake it up** works from the
  same network, if Wake-on-LAN is on in the computer's settings.
- **Tell me when it stops** (under More): leave a program working, and get a message with a
  picture once nothing changes in its window anymore.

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
rw notify "Look" --screenshot                   # with a picture of the screen
rw run -- cargo test                            # runs it, then says how it ended and how long it took
rw run --name "Nightly backup" -- ./backup.sh
rw send report.pdf                              # a file to download on the phone
```

`rw ask` waits for your answer and prints it. On the phone the choices are buttons in the
notification; without choices you write the answer there.

```bash
answer=$(rw ask "Which server?" -o Staging -o Production --timeout 10m)
rw confirm "Deploy now?" && ./deploy.sh         # exit code 0 for yes, 1 for no, 2 for no answer
```

Any program or AI agent that can run a command can use it. For example, put this in the
instructions of your agent (`CLAUDE.md`, `AGENTS.md`, …):

```
When you finish a task, run:
rw notify "<what happened, in a few words>" "<details in one or two sentences>"
When you need a decision from me, run this and use what it prints:
rw ask "<question>" -o "<choice>" -o "<another choice>" --text
```

### Claude Code

```bash
rw connect claude        # `rw disconnect claude` undoes it
```

or the button in the Remote Work window. From then on, when nobody has touched the computer
for a minute, Claude Code's permission requests and questions appear on the phone with their
choices, and a message arrives when it is done. While you are at the computer, it asks there
as always. This adds hooks to `~/.claude/settings.json` and leaves everything else in it alone.

Messages arrive while the app is closed, after the phone restarts, and those sent while
the phone was offline come later. Only "Force stop" in Android's settings ends this, until
the app is opened again. Some phone makers also stop apps to save battery: allow Remote
Work to run in the background if messages come late.

## Code

```
crates/protocol   wire protocol shared by agent and app (JSON + binary over WebSocket)
crates/agent      desktop agent (Rust): screen capture, input injection, terminals, files, pairing,
                  mDNS, tunnels; and the `rw` command
mobile/           phone app (Flutter): saved computers, LAN discovery, QR pairing, remote view,
                  terminal, files, questions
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
| Three-finger slide | move the zoomed view | move the zoomed view |

A keyboard connected to the phone works too, with its shortcuts.

## Test against a live agent

```bash
# Inside mobile/. The connection, without the app's screens; needs target/debug/rw:
AGENT_PIN=123456 flutter test test/live_agent_test.dart
# The whole app on a phone or simulator; the file tells what the agent needs:
flutter test integration_test -d <device> --dart-define=AGENT_PIN=123456 --dart-define=AGENT_HOST=192.168.1.20
```

GitHub Actions does both with the finished packages: the first on Linux, Windows and
macOS, the second on a simulated iPhone, of which it keeps pictures (`ios-test`).

## Releases

Every push to `main` and every pull request builds and tests all platforms; "Run workflow"
under Actions does it for any branch. A version tag also prepares a draft release. Use the
version in `Cargo.toml`, `crates/*/Cargo.toml` and `mobile/pubspec.yaml`:

```bash
git tag v0.2.0 && git push origin v0.2.0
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
