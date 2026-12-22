# Remote Work

Control your computer from your phone: see the screen, touch to control, type
(including voice dictation). Phone mic → computer mic and access from outside
the home network are the next phases.

```
crates/protocol   wire protocol shared by agent and app (JSON + binary over WebSocket)
crates/agent      desktop agent (Rust): screen capture, input injection, pairing, mDNS
mobile/           phone app (Flutter): saved computers, LAN discovery, QR pairing, remote view
```

## Run

```bash
cargo run --release -p agent          # prints address, PIN and a pairing QR code
cd mobile && flutter run              # with the phone connected over USB
```

On first use, scan the QR code (or tap the computer under "Nearby" and enter
the PIN). The phone stores a token, so later it connects with one tap.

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
