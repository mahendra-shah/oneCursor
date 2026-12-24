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

**Website:** https://mahendra-shah.github.io/oneCursor/ · **Download:** [latest release](https://github.com/mahendra-shah/oneCursor/releases/latest)

## Overview

oneCursor makes your Mac look like a standard **Bluetooth LE keyboard, mouse and media remote** (HID over GATT). Phones and tablets already support those, so the other device needs no app, no account and no network connection. You pair it once from that device's own Bluetooth settings.

When the pointer crosses a screen edge you've assigned to a device, your Mac's keyboard, trackpad and mouse drive that device instead. Push back across the edge to return.

**Status:** the macOS host is verified on hardware with an iPhone. The Windows host is new: the pointer, clicks and scrolling are checked with an iPhone, other devices are not yet ([Windows](#windows)). A Linux host will use the same platform-independent engine. Results for each device and OS: [docs/compat-matrix.md](docs/compat-matrix.md). Full design: [SPEC.md](SPEC.md).

## Features

**Control**
- **Edge-warp:** each device sits on an edge of your screen (left, right, top or bottom). On iPhone and iPad the pointer appears at the matching height, both on the way in and on the way back.
- **Several devices at once,** each with its own pointer speed, scroll direction and orientation.
- **Share an edge:** a device can cover the whole edge, half of it or a third, so a phone and a tablet can both sit on your right.
- **Chain devices:** put a device beside another device instead of beside the Mac. The pointer flows Mac → laptop → phone and back without returning to the Mac in between. On iPhone and iPad oneCursor knows exactly where the pointer is; on Android and Windows it estimates it, so crossing to the next device takes a firm push at the far side.
- **Layouts:** save the desk as a layout ("Home desk", "Office") and switch from the top of Arrange or the menu bar; every device glides back to where it sat. The layout in use remembers each change.
- **Full input:** typing (by physical key position, so the device's own keyboard layout applies), click, tap-to-click, drag, scroll, and media/volume keys.
- **Shortcuts:**

  | Shortcut | Action |
  |---|---|
  | `Ctrl` + `Option` + `1`…`9` | Jump straight to device 1–9 (press again to come back) |
  | `Ctrl` + `Option` + `0` | Back to the Mac from any device, however many are chained |
  | `Ctrl` + `Option` + `W` | Toggle the last-used device |
  | `Left Ctrl` × 3 | Always return to the Mac (failsafe) |
  | `Ctrl` + `Option` + `V` (while on a device) | Type this Mac's clipboard text on the device, as keystrokes (US layout; any key stops it) |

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
- **A real window when you want one.** Open oneCursor from Finder, Spotlight or the menu bar. **Arrange** draws your displays and devices to scale: drag a device to the edge it should sit beside, or beside an iPhone/iPad to chain it, with an inspector for its settings. **Devices**, **Feedback** (animation previews, colour, size, sound, haptic), **Shortcuts** and **General** (live resource use, permission status, startup) hold the rest. Close it and oneCursor goes back to the menu bar; at login it starts quietly there.
- Open at login; settings persist across restarts and reinstalls.
- Built-in diagnostics for permissions, Bluetooth state, connected devices and latency.

## Requirements

| | |
|---|---|
| **Host** | macOS 13 or later with Bluetooth LE, or [Windows](#windows) |
| **Devices** | iPhone / iPad (iOS / iPadOS 13+), Android phones and tablets · laptops and PCs: not tested yet, coming in the next version |
| **Build** | Rust (stable, 2024 edition), Xcode Command Line Tools |

## Installation

### Download

1. Get `oneCursor-0.2.0-macOS-arm64.dmg` from [Releases](https://github.com/mahendra-shah/oneCursor/releases) (Apple silicon Macs).
2. Open the DMG and drag **oneCursor** onto **Applications**.
3. Open oneCursor. The build isn't notarized by Apple yet, so macOS blocks the first launch: open *System Settings › Privacy & Security*, scroll down and click **Open Anyway** next to the oneCursor message, then confirm.

### Build from source

```sh
git clone https://github.com/mahendra-shah/oneCursor.git
cd oneCursor
scripts/install-macos.sh
```

The script builds a release binary, bundles and signs `oneCursor.app`, installs it to `/Applications` and starts it. It signs with your Apple Development identity if one is in the keychain, otherwise ad hoc (set `OC_SIGN_IDENTITY` to choose one).

> macOS ties privacy permissions to the code signature. Use the same identity for every build, or you'll have to grant the permissions again.

## Windows

Windows 10 (version 2004) or later, 64-bit, with a Bluetooth adapter that supports the *LE peripheral role*. Many recent built-in adapters do; Bluetooth 4 USB sticks usually don't. oneCursor checks this when it starts and says so.

```powershell
powershell -ExecutionPolicy Bypass -File scripts\install-windows.ps1
```

This builds oneCursor (Rust and the Visual Studio Build Tools are needed), installs it for your user and starts it. Pair from the device: it finds the PC under the PC's own name.

- The shortcuts are `Ctrl+Alt` instead of `Ctrl+Option`. The left Ctrl key three times always brings the pointer back.
- **Android:** Windows can only offer Bluetooth Low Energy. Some phones insist on classic Bluetooth for keyboards; those pair but never connect.
- **Android TV** isn't supported yet: its search lists only devices of the keyboard or remote class, as we saw from a Mac. Not tried from Windows.
- **See its screen** (Windows host only): on *Arrange*, choose a device and press *See its screen*. A computer shares its screen from a page in its browser, which oneCursor can open there for you; both must be on the same network, and the browser warns once because the page comes from your PC. Many Android phones (Samsung Smart View and similar, not Google Pixel) and Windows PCs (Win+K) can use this PC as a wireless display instead. iPhone and iPad can't: Apple sends their screen only over AirPlay. The first time, Windows asks to let oneCursor through its firewall. Nothing is recorded, and nothing listens once the window is closed.
- **Programs run as administrator** keep the keyboard and mouse while they are in front, so crossings stop there.
- Settings: `%APPDATA%\oneCursor`. Log: `%LOCALAPPDATA%\oneCursor\oneCursor.log`.
- [Privacy policy](https://mahendra-shah.github.io/oneCursor/privacy.html). For the Microsoft Store package see [packaging/windows/SUBMIT.md](packaging/windows/SUBMIT.md).

## Getting started

1. **Grant permissions.** On first launch, allow **Bluetooth**, then grant **Accessibility** and **Input Monitoring** in *System Settings › Privacy & Security*. Relaunch oneCursor when prompted.
2. **Pair from the device.**
   - **iPhone / iPad:** open *Settings › Bluetooth*. iOS lists the accessory under **your Mac's name**, not "oneCursor". To see a pointer, turn on *Settings › Accessibility › Touch › AssistiveTouch*.
   - **Android:** open *Settings › Connected devices › Pair new device*.
3. **Place it.** oneCursor asks what kind of device it is and which edge of the screen it sits on. Push the pointer past that edge to start.

Open oneCursor again any time (Finder, Spotlight, or the menu bar icon › **Open oneCursor…**) to rearrange devices and change settings.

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
design/            HTML mockups the Arrange window was designed from (open in a browser)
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

- **No Linux host yet.** macOS and Windows are supported; see [Windows](#windows) for what differs there.
- **Android uses classic Bluetooth.** Many Android phones pair with a Mac over classic Bluetooth and ignore Bluetooth LE keyboards, so oneCursor also offers a classic keyboard/mouse; it connects to the phone from the Mac. Nothing to install on the phone.
- **Not notarized; Apple silicon only.** The downloadable build is signed ad hoc, so macOS asks you to allow it once (see *Installation*). Intel Macs can build from source.
- **Android TV can't pair with a Mac host.** Its pairing screen lists only devices whose Bluetooth class is keyboard/mouse, which macOS can't present. A Linux host will cover it (see the [matrix](docs/compat-matrix.md)).
- **iPhone/iPad orientation** is a manual per-device setting. There is no rotation signal without an app on the device.
- **Trackpad gestures** are blocked rather than translated while on an iPhone. iOS has no gesture HID; iPad trackpad passthrough is planned.

## Roadmap

- [x] macOS host with iPhone/iPad and Android support
- [x] Multi-device edge assignment, crossing animations, settings window
- [x] Memory and CPU optimisation; latency measurement
- [x] Shared edges and device-to-device chaining
- [x] Arrange window (drag devices to where they sit)
- [ ] Linux host (BlueZ), which also unlocks Android TV
- [x] Windows host
- [ ] USB bridge dongle (ESP32-S3 / nRF52840) for TVs and locked-down hosts
- [ ] iPad trackpad gesture passthrough

## How it works

Every keystroke and pointer movement takes one short path. Nothing on it polls, and nothing slow (drawing, sound, disk) runs on it.

```mermaid
flowchart LR
    IN(["⌨️ 🖱️<br/>Your keyboard<br/>and trackpad"]):::you
    subgraph MAC ["Your Mac · oneCursor (one process)"]
        direction LR
        TAP["<b>Input capture</b><br/>CGEventTap<br/><i>&lt; 1 ms</i>"]:::hot
        ENG["<b>Engine</b><br/>edge state machine,<br/>key ownership<br/><i>pure Rust, &lt; 1 ms</i>"]:::hot
        SCH["<b>Scheduler</b><br/>30 ms motion grid,<br/>coalescing, click holds<br/><i>sleeps until due</i>"]:::hot
        BLE["<b>Bluetooth HID</b><br/>CoreBluetooth<br/>peripheral"]:::hot
        CUR["Cursor control<br/>park / restore"]:::cold
        FX["Feedback<br/>animation · sound · haptic<br/><i>deferred, off the input path</i>"]:::cold
        TAP --> ENG --> SCH --> BLE
        ENG -. "on crossing" .-> CUR
        ENG -. "on crossing" .-> FX
    end
    DEV(["📱 iPhone · iPad · Android<br/><i>no app installed</i>"]):::you
    IN --> TAP
    BLE == "BLE link<br/>+1 connection interval<br/>≈ 15–30 ms" ==> DEV

    classDef you fill:#f6f2ea,stroke:#6f685c,color:#2b2924
    classDef hot fill:#1f3a5f,stroke:#1f3a5f,color:#ffffff
    classDef cold fill:#ffffff,stroke:#9a9284,color:#2b2924,stroke-dasharray:4 3
    style MAC fill:#fbf9f4,stroke:#c9c0b0,color:#2b2924
```

Control moves between the Mac and a device through one small state machine. Every way out of *On a device* releases all held keys and buttons first, which is why nothing gets stuck.

```mermaid
%%{init: {"theme": "neutral"}}%%
stateDiagram-v2
    direction LR
    [*] --> OnMac
    OnMac: On the Mac
    OnDevice: On a device
    OnMac --> OnDevice: push past its edge,<br/>or ⌃⌥1…9
    OnDevice --> OnMac: push back across the edge,<br/>⌃⌥ same number, or Left ⌃ ×3
    OnDevice --> OnMac: disconnect · sleep · lock ·<br/>secure input · Bluetooth reset · quit
    note right of OnDevice
        Every exit releases all keys
        and buttons before control returns.
        Proven by a 4,000-case property test.
    end note
```

## System footprint

oneCursor is built to be negligible on your hardware: one small native process with no helpers, no network access, and nothing running unless there's input to send. All figures were measured on a MacBook Pro (macOS 27) controlling an iPhone. Method and raw results are in the [compatibility matrix](docs/compat-matrix.md) (rows P9–P12).

| | Measured | How |
|---|---|---|
| **Install size** | 1.7 MB app (1.1 MB binary) | `du`. Native Rust; no bundled runtime or frameworks |
| **Memory at launch** | 14 MB | `footprint` |
| **Memory after heavy use** | 18–27 MB | after many animated crossings. Animation windows are released 3 s after each crossing |
| **Memory with the window open** | ~46 MB at the default size · ≤ 57 MB after rapid page switching · 80–120 MB maximised on a Retina display while dragging | `footprint` and the `ONECURSOR_SNAPSHOT=-` probe. Mostly the window's own 8-bit pixel buffers; closing the window frees them (~31 MB after) |
| **CPU while idle** | ~0 % | nothing polls; the process sleeps on the run loop |
| **CPU while controlling a device** | 1.4–2.0 % of one core | per-session `getrusage`, logged on return |
| **Timer wakeups while controlling** | 5–14 per second | was ~510/s before the scheduler learned to sleep until the next due report |
| **CPU while an animation plays** | 6.5–8.9 % of one core, for < 1 s | `onecursor bench-fx`, worst case of back-to-back crossings |
| **Pointer latency** | p50 25 ms · p95 58 ms | input → report handed to Bluetooth, per session |
| **Key and click latency** | ~0 ms | sent immediately. A tap's release waits out the 80 ms hold iOS needs to count a click |
| **Network** | none | no networking code. Nothing leaves the Mac except the Bluetooth link to your own devices |
| **Background processes** | 1 | no daemons, no helper tools, no kernel extensions |

Where a pointer movement's time goes, end to end:

```mermaid
%%{init: {"theme": "neutral"}}%%
sequenceDiagram
    autonumber
    participant H as Your hand
    participant M as oneCursor (Mac)
    participant R as Bluetooth radio
    participant P as iPhone
    H->>M: move the trackpad
    Note over M: capture + engine: under 1 ms
    Note over M: wait for the next 30 ms slot<br/>(smooth motion on iOS): 0–30 ms
    M->>R: report handed over (p50 25 ms from input)
    Note over R: next connection event: ≈ 15–30 ms
    R->>P: HID report
    Note over P: pointer moves
```

You can check your own numbers at any time: **Permissions & diagnostics…** in the menu bar shows the latency of your latest session, and every session writes a `session:` line (time, CPU, wakeups, latency) to `~/Library/Logs/oneCursor.log`.

## License

Released under the [MIT License](LICENSE).
