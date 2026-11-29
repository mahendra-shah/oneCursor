<p align="center">
  <img src="assets/AppIcon-1024.png" alt="oneCursor app icon" width="160">
</p>

<h1 align="center">oneCursor</h1>

<p align="center">
  <strong>One mouse and keyboard for your Mac and your phone.</strong><br>
  Push the pointer off the edge of your Mac's screen and keep working on your iPhone, iPad or Android device.<br>
  Nothing to install on the other device.
</p>

<p align="center">
  <img alt="Platform: macOS 13+" src="https://img.shields.io/badge/platform-macOS%2013%2B-black">
  <img alt="Language: Rust" src="https://img.shields.io/badge/language-Rust-b7410e">
  <img alt="Transport: Bluetooth LE HID" src="https://img.shields.io/badge/transport-Bluetooth%20LE%20HID-0a84ff">
  <img alt="Tests: 75 passing" src="https://img.shields.io/badge/tests-75%20passing-2ea44f">
  <img alt="License: MIT" src="https://img.shields.io/badge/license-MIT-blue">
</p>

---

## Overview

oneCursor makes your Mac look like a standard **Bluetooth LE keyboard, mouse and media remote** (HID over GATT). Phones and tablets already support those, so the other device needs no app, no account and no network connection. You pair it once from that device's own Bluetooth settings.

When the pointer crosses a screen edge you've assigned to a device, your Mac's keyboard, trackpad and mouse drive that device instead. Push back across the edge to return.

**Status:** the macOS host is verified on hardware with an iPhone. Windows and Linux hosts will use the same platform-independent engine. Results for each device and OS: [docs/compat-matrix.md](docs/compat-matrix.md). Full design: [SPEC.md](SPEC.md).

## Features

**Control**
- **Edge-warp:** each device gets its own screen edge (left, right, top or bottom). On iPhone and iPad the pointer appears at the matching height, both on the way in and on the way back.
- **Several devices at once,** each on its own edge with its own pointer speed, scroll direction and orientation.
- **Full input:** typing (by physical key position, so the device's own keyboard layout applies), click, tap-to-click, drag, scroll, and media/volume keys.
- **Shortcuts:**

  | Shortcut | Action |
  |---|---|
  | `Ctrl` + `Option` + `1`…`9` | Jump straight to device 1–9 (press again to come back) |
  | `Ctrl` + `Option` + `W` | Toggle the last-used device |
  | `Left Ctrl` × 3 | Always return to the Mac (failsafe) |

**Feedback**
- **Five crossing animations:** Portal Glow, Elastic Membrane, Velocity Sparks, Sonar Ripple, Edge Laser Sweep.
- **Proximity glow** as the pointer approaches a device edge.
- **Customisable:** five accent colours, size from 0.5× to 2×, and a live preview.
- **Optional sound and Force Touch trackpad haptic.**

**Reliability**
- **No stuck keys or buttons.** Each key belongs to the side that saw it pressed, and everything is released on return, disconnect, sleep, Bluetooth reset, secure input and quit. A property test runs 4,000 random multi-device input sequences to check this.
- **Self-healing Bluetooth.** After a Bluetooth reset or sleep, oneCursor republishes its services and the device reconnects on its own, in 2–6 s in tests.
- **Mac gestures are blocked while you're on a device,** so a swipe never moves the Mac behind you.

**App**
- Lives in the menu bar, with a Settings window covering devices, edges, animation, colour, size, sound and haptic.
- Open at login; settings persist across restarts and reinstalls.
- Built-in diagnostics for permissions, Bluetooth state, connected devices and latency.

## Requirements

| | |
|---|---|
| **Host** | macOS 13 or later with Bluetooth LE |
| **Devices** | iPhone / iPad (iOS / iPadOS 13+), Android phones and tablets |
| **Build** | Rust (stable, 2024 edition), Xcode Command Line Tools |

## Installation

```sh
git clone <this repository>
cd one-cursor
scripts/install-macos.sh
```

The script builds a release binary, bundles and signs `oneCursor.app`, installs it to `/Applications` and starts it. It signs with your Apple Development identity if one is in the keychain, otherwise ad hoc (set `OC_SIGN_IDENTITY` to choose one).

> macOS ties privacy permissions to the code signature. Use the same identity for every build, or you'll have to grant the permissions again.

## Getting started

1. **Grant permissions.** On first launch, allow **Bluetooth**, then grant **Accessibility** and **Input Monitoring** in *System Settings › Privacy & Security*. Relaunch oneCursor when prompted.
2. **Pair from the device.**
   - **iPhone / iPad:** open *Settings › Bluetooth*. iOS lists the accessory under **your Mac's name**, not "oneCursor". To see a pointer, turn on *Settings › Accessibility › Touch › AssistiveTouch*.
   - **Android:** open *Settings › Connected devices › Pair new device*.
3. **Place it.** oneCursor asks what kind of device it is and which edge of the screen it sits on. Push the pointer past that edge to start.

You can change everything later from the menu bar icon › **Settings…**

## Performance

All figures below were measured on hardware, a Mac controlling an iPhone. Details are in the [compatibility matrix](docs/compat-matrix.md).

| Metric | Result |
|---|---|
| Memory | 14 MB at launch, 18–21 MB after animations |
| CPU while controlling a device | 1.4–2.0 % of one core, about 5–14 wakeups/s |
| CPU while idle | ~0 % |
| Pointer latency (input → handed to Bluetooth) | p50 25 ms / p95 58 ms |
| Key press latency (input → handed to Bluetooth) | ~0 ms |

The Bluetooth link adds one connection interval on top of these figures, about 15–30 ms on iPhone. Pointer motion is sent on a fixed 30 ms grid, which iOS needs to move the pointer smoothly. Taps are held for at least 80 ms so iOS registers them as clicks. Open *Permissions & diagnostics…* to see the latency of your own latest session.

## Architecture

```
crates/oc-hid      no_std: HID report descriptors, report packing, key-position tables, descriptor checker
crates/oc-engine   platform-independent core: multi-device edge state machine, key ownership,
                   pointer models (relative / absolute / D-pad), report scheduler
crates/oc-config   settings and device registry (TOML)
crates/oc-macos    CoreBluetooth peripheral, CGEventTap capture, cursor control, menu bar,
                   settings window, Core Graphics animations, login item
apps/onecursor     the application
scripts/           bundle, sign, install, run, icon generation
```

The engine is pure logic with no OS dependencies: it turns input events into HID reports and edge transitions. Each platform crate supplies only input capture, cursor control and the Bluetooth peripheral, which is what makes Windows and Linux hosts a backend-only job.

## Development

```sh
cargo test --workspace --release              # 74 unit tests + the stuck-key property test
scripts/run-macos.sh                          # run the bundled build from target/
scripts/run-macos.sh doctor                   # permissions and Bluetooth report
target/release/onecursor bench-fx [style]     # animation CPU/memory benchmark
target/release/onecursor --help               # all options
```

| File | Location |
|---|---|
| Logs | `~/Library/Logs/oneCursor.log` |
| Settings | `~/Library/Application Support/oneCursor/config.toml` |

## Known limitations

- **macOS host only for now.** Windows and Linux backends are next.
- **Android TV can't pair with a Mac host.** Its pairing screen lists only devices whose Bluetooth class is keyboard/mouse, which macOS can't present. A Linux host or a small USB bridge dongle will cover it (see the [matrix](docs/compat-matrix.md)).
- **iPhone/iPad orientation** is a manual per-device setting. There is no rotation signal without an app on the device.
- **Trackpad gestures** are blocked rather than translated while on an iPhone. iOS has no gesture HID; iPad trackpad passthrough is planned.

## Roadmap

- [x] macOS host with iPhone/iPad and Android support
- [x] Multi-device edge assignment, crossing animations, settings window
- [x] Memory and CPU optimisation; latency measurement
- [ ] Linux host (BlueZ), which also unlocks Android TV
- [ ] Windows host
- [ ] USB bridge dongle (ESP32-S3 / nRF52840) for TVs and locked-down hosts
- [ ] iPad trackpad gesture passthrough

## License

Released under the [MIT License](LICENSE).
