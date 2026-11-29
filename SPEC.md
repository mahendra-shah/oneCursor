# oneCursor: Research, Critique and Redesigned Spec

> Status: research complete, pre-implementation. Date: 2026-11-29.
> Evidence labels used below:
> **[V]** verified this session from a primary or project source ·
> **[R]** reported by one third-party project or forum post, not independently confirmed ·
> **[K]** prior engineering knowledge, not re-checked this session ·
> **[S]** must be confirmed in the Phase 0 spike before we build on it.
> The rewritten build prompt for a coding agent is in [PROMPT.md](PROMPT.md).

---

## 0. TL;DR

1. **The core idea works, and it works on all three desktop OSes, with no hardware and no app on the phone.**
   - Windows: WinRT `GattServiceProvider` can publish HID service `0x1812`. Two open-source projects ship this today **[V]**.
   - macOS: `CBPeripheralManager` rejects 16-bit SIG UUIDs but **accepts the expanded 128-bit form** `00001812-0000-1000-8000-00805F9B34FB`. Verified on macOS 14.8.9 and reported working on macOS 26 **[R]**.
   - Linux: BlueZ's D-Bus GATT API (`GattManager1.RegisterApplication` + `LEAdvertisingManager1`) is the most flexible of the three **[V]**.
2. **The space is not empty, but nobody has finished it.** Existing tools are single-OS, single-target, hotkey-only, or need an app on both ends. None does *three host OSes × every target × edge-warp with accurate cursor continuity*. That is the gap.
3. **The original prompt has about 20 load-bearing mistakes or omissions** (§2). The biggest:
   - It promises "zero latency" when the phone sets the BLE connection interval: 15–30 ms was measured on Windows.
   - It uses .NET 8, which reached end of support on 2026-11-10 and is Windows-only in practice.
   - It maps **VK codes** instead of **physical scancodes**, which breaks every non-US layout.
   - It uses int8 mouse deltas, which overflow on high-DPI flicks.
   - It has no way to know where the phone's cursor is, so the return trip is guesswork.
   - Its stuck-key handling misses the hardest case: keys that are already held when you cross the edge.
   - It ignores the real #1 user pain, which is **reconnect after restart**.
4. **The disruptive version** adds five things:
   - A Rust core shared by all three OSes, plus optional dongle firmware.
   - **Absolute-pointer mode** on iOS/iPadOS, so the cursor continues at the exact height it left the PC.
   - A *pessimistic-estimate* cursor model for Android.
   - A **transport ladder** that picks the best link automatically: native BLE → USB AOA cable (Android, ~1 ms, no ADB) → optional $8 bridge dongle.
   - A spatial layout canvas, target-aware profiles (iOS, Android, Android TV, other PCs), and a built-in "doctor" for pairing problems.

---

## 1. What the research found

### 1.1 Platform feasibility

| Host OS | API | Publish HID 0x1812? | Known limits |
|---|---|---|---|
| **Windows 10 2004+ / 11** | WinRT `GattServiceProvider` | **Yes [V]** (windows-ble-hid, BlueShare) | Cannot set GAP Appearance or custom advertising sections, so the PC advertises as a *computer* **[V]**. `StartAdvertising` reliably reaches `Started` only with `IsConnectable` and `IsDiscoverable` both true **[V]**. Windows already exposes its own Device Information service (0x180A) **[V]**. Needs a radio with LE peripheral role (`BluetoothAdapter.IsPeripheralRoleSupported`) **[V]**. The host negotiates the interval: 15 ms and 30 ms measured; a fixed 10 ms send rate built a backlog and pointer trail **[V]**. |
| **macOS 13+** | CoreBluetooth `CBPeripheralManager` | **Yes, 128-bit UUID form only [R]** | 16-bit `1800/1801/1812/180A/180F` are rejected with `CBErrorUUIDNotAllowed`, while the expanded forms are accepted **[R]**. GAP is provided by the system and must not be added **[R]**. Every report attribute must require encryption; otherwise the host subscribes but *nothing works and nothing errors* **[R]**. Advertisement must stay ≤31 bytes, so keep the name short **[R]**. A process without `NSBluetoothAlwaysUsageDescription` aborts (SIGABRT 134) **[R]**. Classic HID device role is impossible: `bluetoothd` owns the HID L2CAP ports **[R]**. Apple engineers say this path is undocumented **[V]**. |
| **Linux (BlueZ 5.x)** | D-Bus `org.bluez.GattManager1` + `LEAdvertisingManager1` | **Yes [V]** | Most control: Appearance and local name can be set **[K]**. BlueZ's `input`/`hog` plugins may need `--noplugin=input,hog` to avoid conflicts **[R][S]**. Services are auto-unregistered if the process drops off D-Bus **[V]**, which gives us crash cleanup for free. |
| iOS/iPadOS as *host* (sender) | — | **No [V]** | Apple DTS: *"iOS apps are not allowed to publish HID over GATT Profile (HOGP) services."* Out of scope. |

### 1.2 Target (receiver) behaviour

| Target | Keyboard | Pointer | Notes |
|---|---|---|---|
| Android 12+ phones and tablets | Yes | Yes (relative) | Android 16 works; one Android 11 device failed **[V]**. Android needs **0x1812 in the advertisement**, not just in GATT, or it binds no HID profile **[R]**. After the PC-side provider restarts, Android often needs a manual **Connect** tap, or a forget and re-pair **[V]**. |
| iPhone | Yes | **Only with AssistiveTouch on** **[V]** | **Absolute pointer (X/Y 0–32767) maps straight to the screen** **[R]**, but iOS *ignores the absolute pointer's buttons*, so clicks go through a separate relative mouse report **[R]**. One report says a composite keyboard+mouse loses Shift and isn't classed as a hardware keyboard **[R]** (Apple did not confirm). Another project says Shift works **[R]**. This conflict must be settled in a spike. iOS derives pointer acceleration from report *arrival rate* **[R]**. iOS 26.4.x had AssistiveTouch pointer regressions **[R]**. |
| iPadOS | Yes | Native pointer **[K]** | Trackpad support is documented for iPadOS 14.5+ (Apple guidelines, trackpad chapter) **[R]**. |
| Android TV / Google TV | Mostly | Partial | Sony: right-click and scroll wheel may *not* work; clicks can fail with some settings **[V]**. TV needs a **D-pad mode**. |
| macOS / Windows PCs as targets | Yes | Yes | Both work as zero-install targets **[V]**. A Windows target may pair the *Classic* entry of a dual-mode PC by mistake and then never reconnect over LE **[V]**. |
| Samsung Tizen TV | — | — | Cannot pair **[V]**. |
| iOS connection interval | — | — | Apple minimum is 15 ms, with 11.25 ms *may be* accepted for HID; 7.5 ms is not honored **[V]**. |

### 1.3 Competitive landscape

| Product | Host → Target | Needs app on target? | Edge switching | Gap we exploit |
|---|---|---|---|---|
| **windows-ble-hid** (C#, MIT, 37★, active) **[V]** | Windows → Android/iOS/Mac/Win | No | **No**, hotkeys only; edge-switching is an open feature request | Windows-only; no cursor model; no media keys; no sensitivity scaling ("4K→1280p feels ~3× too fast"); reconnect pain |
| **BlueShare** (Python, 1★) **[V]** | Windows → Android tablet | No | Yes, with calibrated *pessimistic estimate* | Windows-only; Android-tablet-only; Python runtime |
| Mac_iPhone_touch / iphone-use / clak **[R]** | macOS → iPhone | No | No (automation / remote) | Mac→iPhone only |
| Deskflow / Input Leap / Synergy / lan-mouse **[V]** | Desktop ↔ desktop | **Yes** | Yes | Can't reach phones without an app |
| Mouse Without Borders, Logitech Flow, Universal Control, Samsung Multi Control **[K]** | Vendor/OS-locked | Yes, or vendor-locked | Yes | Locked ecosystems |
| scrcpy `--otg` **[V]** | Desktop → Android over USB (AOA HID) | No (no ADB needed) | No | Wired, single-target, no edge logic. **We borrow the transport.** |
| DeskHop (RP2040 hardware) **[V]** | Hardware box → 2 PCs over USB | No | Yes (absolute coords) | Needs hardware, USB-only, 2 PCs, no phones |
| ESP32 BLE keyboard firmwares **[V]** | MCU → anything | No | No | Building blocks only |

**Positioning:** *"Universal Control for everything with a Bluetooth chip. Any desktop OS to any phone, tablet, TV or PC, nothing installed on the other side."*

---

## 2. Challenging the original prompt, point by point

| # | Original prompt says | Problem | Redesign |
|---|---|---|---|
| 1 | "zero-latency" | BLE is clocked by the **host's** connection interval: 15–30 ms on Windows, ≥11.25–15 ms on iOS. A Windows peripheral can't force the interval. | Promise and *measure* **"<1 frame of added latency on USB, one connection interval (p50) on BLE."** Ship a built-in latency meter. |
| 2 | C# / .NET 8, `net8.0-windows` | .NET 8 support ended **2026-11-10**. The TFM is Windows-only. CoreBluetooth and BlueZ interop from .NET means three codebases. The GC adds jitter to a real-time input path. | **Rust core** plus thin per-OS backends (§4). One HID crate is shared with the dongle firmware. Idle RAM goal: ~15–25 MB. |
| 3 | 4 modules | No transport abstraction, no target profiles, no safety/watchdog layer, no remote-cursor model. | 8 crates (§4.1). |
| 4 | "Appearance Combo Keyboard/Mouse" | Impossible on Windows and not provided on macOS. | Don't depend on it. Always put **0x1812 in the advertisement** where the API allows (Android needs it). Set Appearance only on Linux and the dongle. |
| 5 | Publish DIS 0x180A with PnP ID | Windows already exposes a system DIS. macOS gives a *duplicate* DIS (system + app) **[R]**. Spec-required, but hosts tolerate a missing PnP ID. | Per-platform: Windows uses the system DIS; macOS publishes the expanded-UUID DIS with PnP ID (spike: does the duplicate break anything?); Linux and dongle publish a full DIS. |
| 6 | Mouse report: int8 X/Y, 3 buttons | At 33–66 reports/s, int8 caps speed at 127 counts per report. High-DPI flicks clip or need splitting. No back/forward, no horizontal scroll. | **int16 X/Y**, 5 buttons, vertical wheel + **AC Pan** (horizontal), plus a sub-pixel accumulator. All reports ≤20 bytes, so no MTU negotiation is needed. |
| 7 | "Track a virtual remote cursor" (one line) | With relative HID you **don't know where the phone's cursor is**, so returning is guesswork. This is the hardest UX problem and it's hand-waved. | **Remote Cursor Model** (§5.3): exact *absolute* mode on iOS/iPadOS, a pessimistic dead-reckoning estimate plus edge re-sync on Android, and a calibration wizard. |
| 8 | "Map VK codes → HID usages" | VK codes are *layout-dependent*. On AZERTY or German they produce wrong keys. HID sends **physical positions**; the target's layout decides the character (windows-ble-hid issue #7: German layout on iOS). | Map **physical scancodes** (Win `scanCode`+E0 flag, mac `CGKeyCode`, Linux evdev `KEY_*`) → HID Usage page 0x07. Separate layout-aware "type text" engine for paste. |
| 9 | One composite keyboard+mouse | On iPhone, reportedly strips Shift and isn't classed as a hardware keyboard **[R]**; another project reports no issue. | Make descriptor topology **configurable per target**: (a) one composite service, (b) two HID service instances, (c) keyboard-only, with the pointer enabled only while warped. Phase 0 decides the defaults. |
| 10 | 120 ms dwell **or** push velocity | Dwell alone misfires on scrollbars and close buttons. Velocity alone misfires on fast flings. No protection for drags, corners or full-screen games. | **Push-pressure model:** accumulate raw counts *past* the edge (no cursor motion), decay over time, and fire at a threshold. Add a corner dead-zone, a drag guard, a fullscreen/game guard, and per-segment edges (§5.2). |
| 11 | "Clamp cursor to centre of primary monitor" | A visible jump that fires hover effects and tooltips under the centre point. | **Park the cursor at the entry point**, hidden, and read raw deltas. Return to the same place or the mapped height. |
| 12 | Swallow everything via `WH_*_LL` | Ctrl+Alt+Del / Win+L can't be blocked. UAC secure desktop drops hooks. Elevated foreground windows can defeat a non-elevated hook. Apps that grab the keyboard win the hook chain **[V]**. Windows silently **removes** a hook that exceeds `LowLevelHooksTimeout` **[K]**. | Hook callbacks do *zero* work and only enqueue. A watchdog re-installs hooks. Optional signed `uiAccess` build. Auto-return to LOCAL on session lock, secure desktop or sleep. Ignore `LLKHF_INJECTED`/`LLMHF_INJECTED` to avoid loops with Deskflow and RDP. |
| 13 | Zero reports on return/disconnect | Misses the hardest cases: **keys held when crossing the edge**. Shift held locally, warp, release: the local OS keeps Shift down forever. Also auto-repeat, sleep, crash, dropped notifications, and hosts stalling until a baseline report **[R]**. | **Key-ownership table** (§5.4): every key-down is owned by the device it went to, and its key-up goes to the same device. Filter OS auto-repeat. Send a baseline report on subscribe. Re-send the held state every 100 ms **[R]**. Dongle watchdog. |
| 14 | One emergency hotkey | A single chord can be stolen by another app or remapped by the OS. Ctrl+Shift+Esc is Task Manager. | Three ways out: (1) configurable chord; (2) **raw-scancode failsafe** (tap Left-Ctrl 3× within 600 ms), checked *before* any remapping; (3) automatic return on disconnect, lock, sleep, secure input or BLE error. On Wayland, the compositor itself can always break capture. |
| 15 | Fixed 60–100 Hz throttle | Wrong in both directions: too fast for a 30 ms interval (backlog, trail **[V]**), too slow for USB. | **Back-pressure scheduler** (§5.5): at most 1–2 notifications in flight. Coalesce to the *latest* motion and never queue stale motion. Keyboard and clicks get priority without being reordered. Steady cadence for iOS. |
| 16 | — (absent) | **Reconnect after reboot is the #1 real-world failure** in windows-ble-hid (issues #2, #3). The dual-mode PC confuses hosts (Classic vs LE entry). Same-iCloud Macs and iPhones misbehave **[R]**. Stale bonds need a full re-pair **[R]**. | Long-lived daemon that owns the GATT server, separate from the UI. Guided per-target pairing wizard ("pick the entry shown as a PC, not the audio one"). **Doctor** that detects a Classic misbind and stale bonds. Optional Android companion for auto-reconnect. The dongle avoids all of it (separate address, no Classic). |
| 17 | — | Many adapters lack the peripheral role. Some Realtek chips connect but never read GATT; cheap CSR clones fail **[V]**. | Startup capability probe, known-good adapter list, and a one-click "get a $8 dongle" path. |
| 18 | — | iPhone needs AssistiveTouch for any pointer **[V]**. | Per-target onboarding card. Keyboard-only fallback. |
| 19 | Android TV listed as a target | Mouse support on TVs is partial **[V]**. | **TV mode:** mouse motion → D-pad steps, left-click → Select, right-click → Back, middle → Home, wheel → D-pad up/down, plus consumer keys (play/pause, volume). |
| 20 | — | **Security.** A BLE HID peripheral is a keystroke-injection device. | LE Secure Connections + bonding. Encryption-required attributes (also required on iOS). Notify **only allow-listed bonded clients**. Advertise discoverably only inside an explicit "Add device" window. **Zero bytes leave the PC in LOCAL state.** Always-visible REMOTE indicator. No network, no telemetry. |

Smaller items the original missed:
- No sensitivity scaling across DPI and screen sizes.
- Scroll uses `WHEEL_DELTA` 120 and needs hi-res accumulation and natural-scroll per target.
- AltGr on Windows injects a fake LCtrl, which must be dropped **[V]**.
- Media keys need the consumer page (0x0C).
- No Caps Lock LED output report. iOS writes the LED output report.
- No multi-target support.
- No full-screen game detection.
- No radio on/off or airplane-mode handling.
- No 2.4 GHz Wi-Fi or BT-audio coexistence warning.
- Phone rotation changes the edge mapping.
- No test strategy.

---

## 3. Product definition (improved)

**One line:** move your mouse off the edge of any Windows, macOS or Linux screen and keep working on your phone, tablet, TV or another computer. Nothing to install on the other side, no hardware required, and nothing ever gets stuck.

### 3.1 Principles
1. **Zero-install on targets is non-negotiable by default.** An optional companion may *enhance* (auto-reconnect, exact Android cursor, clipboard) but is never required.
2. **Safety beats features.** The user must never lose local control, and no key may ever stay held.
3. **Measured, not claimed.** Latency, reconnect success and stuck-key rate are tested in CI on hardware.
4. **Honest per-target capability.** The UI shows exactly what works on *this* target (for example "iPhone: pointer needs AssistiveTouch").

### 3.2 Feature tiers
- **v1 (MVP)**
  - All three host OSes, native BLE.
  - Android, iPhone, iPad, Mac and Windows targets.
  - Edge-warp with a push-pressure trigger.
  - Key ownership and full safety layer.
  - Absolute mode on iOS/iPadOS; dead-reckoning on Android.
  - Tray app, pairing wizard, doctor.
  - Media keys, sensitivity auto-scaling.
- **v1.1**
  - USB AOA transport for Android (auto-switch when a cable is plugged in).
  - Paste-as-typing.
  - TV mode.
  - Multi-target edges (phone right, tablet left).
  - Spatial layout canvas.
- **v2**
  - Open bridge-dongle firmware: ESP32-S3 or nRF52840 for BLE; RP2040/Pico 2 W for BLE + Classic + USB-HID out to wired targets (consoles, BIOS, locked corporate PCs).
  - Precision-touchpad passthrough (native gestures on Android 14+ / iPadOS) **[S]**.
  - Optional companions.

---

## 4. Architecture

```
            +-------------------------- onecursor-daemon (long-lived, starts at login) ---------------------------+
            |                                                                                                    |
 OS input → |  capture/*  ──RawEvent──►  engine (pure, deterministic)  ──HidIntent──►  scheduler ──Report──► transport/* ──► target
            |  (win|mac|wl|x11|evdev)    ├─ edge state machine                       (back-pressure,      (ble-winrt | ble-corebt |
            |        ▲                   ├─ key-ownership table                       coalescing,          ble-bluez | usb-aoa |
            |        │ suppress/park     ├─ motion pipeline (scale, accum)            priority)            bridge-serial | loopback)
            |        └───────────────────├─ remote-cursor model (abs | dead-reckon)
            |                            └─ target profile (remaps, modes)
            |  safety/*: watchdog, release-all, cursor-restore, session/sleep/lock listeners, failsafe chord
            +───────────────▲──────────────────────────────────────────────────────────────────────────────────────+
                            │ local IPC (named pipe / UDS, allow-listed)
                    onecursor-ui (tray + settings + layout canvas + pairing wizard + doctor), launched on demand
```

### 4.1 Crates
| Crate | Responsibility | Notes |
|---|---|---|
| `oc-hid` | Report descriptors, report structs, byte packing, scancode → usage tables, consumer usages | `#![no_std]`, **shared with dongle firmware** (embassy) |
| `oc-engine` | State machine, key ownership, motion pipeline, remote-cursor model, profiles | Pure: no OS calls, no clocks (time is injected). 100% unit-testable, **replayable from recorded traces** |
| `oc-capture-{win,mac,wayland,x11,evdev}` | Global input capture, suppression, cursor hide and park | §6 |
| `oc-transport-{winrt,corebt,bluez,aoa,bridge,loopback}` | Implement `trait HidSink` (`connect`, `send(report, priority)`, `capacity()`, events) | Per-client routing for multi-target |
| `oc-safety` | Watchdog, release-all broadcast, hook re-install, cursor restore on next launch after a crash | Runs on its own thread |
| `oc-daemon` | Wires it together; owns the GATT server for its whole lifetime | Keeps subscriptions alive across UI restarts |
| `oc-ui` | Tray (`tray-icon`), settings and canvas (Slint or egui; *not* a webview, to keep RAM low) | Separate process, started on demand |
| `oc-firmware` (v2) | Bridge dongle: USB CDC in, BLE HID / USB HID out, multi-bond, host-heartbeat watchdog | Reuses `oc-hid` |

Rust bindings to use: `windows` (WinRT + Win32), `objc2-core-bluetooth` / `objc2-app-kit` (macOS), `bluer` (BlueZ, supports GATT server and advertising) **[K]**, `ashpd` + `reis` (Wayland InputCapture / libei) **[K]**, `nusb` (AOA).

### 4.2 Tech stack decision
**Rust everywhere, with thin per-OS layers.** The hard part is the engine logic: state machine, key ownership, cursor model, scheduler. It must behave identically on three OSes and later on a `no_std` dongle. Rust is the only option that covers all of:
- one engine for desktop and firmware;
- no GC on the input path (GC pauses cause stutter, and Windows removes LL hooks that are slow to return);
- memory safety in a process that sees every keystroke;
- maintained bindings for all three Bluetooth APIs.

| Layer | Pick |
|---|---|
| Windows BLE + input | `windows` crate (WinRT `GattServiceProvider`, LL hooks, Raw Input) |
| macOS BLE + input | `objc2` + `objc2-core-bluetooth`; CoreGraphics event tap via FFI. Fallback: ~300-line Swift shim behind a C ABI if `objc2` delegates prove painful |
| Linux BLE / input | `bluer` / `ashpd` + `reis` (InputCapture + libei), `x11rb`, `evdev` |
| USB AOA (later) | `nusb` |
| Hot path | Dedicated threads or the main run loop, lock-free rings (`rtrb`); async only on the control plane (`tokio`, required by `bluer`) |
| UI | `tray-icon` + `egui`/`eframe` (glow) in a separate on-demand process (permissive license, AccessKit, no webview) |
| Config / logs / tests | `serde` + TOML, `tracing`, `proptest`, golden-byte tests, trace replay |
| Packaging | `cargo-packager` + Flatpak; Authenticode; Apple notarization (`.app` with `NSBluetoothAlwaysUsageDescription` is mandatory) |
| Firmware (v2) | `embassy` + `trouble`, `esp-hal` / `embassy-nrf`, reusing `oc-hid` |

Rejected:
- C#/.NET: no CoreBluetooth peripheral binding, GC, 40–60 MB, .NET 8 out of support.
- C++: memory-safety risk in a keystroke-handling process.
- Go: cgo pain with WinRT and ObjC, GC.
- Electron/Tauri UI: webview RAM.
- Native app per OS: three diverging copies of the stuck-key logic.

### 4.3 Why one daemon owns the radio
The GATT server's lifetime equals the reconnect experience. Recreating the provider loses report subscriptions, and Android then needs a manual Connect **[V]**. The daemon starts at login, never restarts for UI changes, and hot-reloads settings. On Linux, BlueZ unregisters our services automatically if we die **[V]**, which gives crash cleanup for free.

---

## 5. Core engine design

### 5.1 HID report map (all reports ≤20 bytes, so the default ATT MTU is enough)
| Report ID | Type | Layout | Purpose |
|---|---|---|---|
| 1 | Input | `mods u8, reserved u8, keys[6] u8` | Keyboard, 6KRO, boot-compatible layout |
| 1 | Output | `leds u8` | Caps/Num/Scroll LEDs (iOS writes this) |
| 2 | Input | `buttons u8 (5 bits), x i16, y i16, wheel i8, pan i8` | Relative mouse (AC Pan = horizontal) |
| 2 | Feature | `resolution multiplier` | Hi-res wheel for targets that support it **[S]** |
| 3 | Input | `usage u16` | Consumer control: media keys, volume, AC Home (0x223), AC Back (0x224), brightness |
| 4 | Input | `x u16, y u16` (0..32767), `buttons u8` | **Absolute pointer** for iOS/iPadOS (buttons ignored by iOS, so clicks use ID 2) |
| 5 | Input | `u8` | System control (sleep/wake), optional |

Each Input report gets its own `0x2A4D` characteristic with Report Reference `0x2908` = `[id, type]`. All report attributes are **encryption-required**. HID Information = `0x11 0x01 0x00 0x02`. Protocol Mode defaults to Report. Boot protocol is optional (BIOS targets go through the dongle in v2). The topology can be switched per target profile (§2 #9).

### 5.2 Edge state machine
States: `LOCAL → ARMING → REMOTE(target) → RETURNING → LOCAL`, plus `SUSPENDED(reason)`, which can be entered from any state.

- **Edges are segments, not whole sides.** The layout canvas maps, for example, "bottom 40% of the right edge of monitor 2" to the phone. Only *outer* edges of the virtual desktop qualify. Mixed-DPI and non-rectangular monitor arrangements are handled in physical pixels.
- **ARMING by push-pressure.** While the cursor sits within 1 px of an armed segment, accumulate raw counts that point *outward*. Decay with τ ≈ 150 ms and fire at a threshold of about 15 counts (tunable; BlueShare uses `entry_push_counts=15` **[V]**). Fast intentional pushes fire in about 40 ms; a resting cursor never fires.
- **Guards, which block ARMING:**
  - Any mouse button is held (drag guard).
  - The cursor is within N px of a corner (hot corners, close buttons).
  - The foreground app is exclusive full-screen or already clipping the cursor (games).
  - The target is not connected or subscribed.
  - Secure input is active (macOS), or the session is locked or on the secure desktop.
- **On warp:**
  1. Snapshot the key-ownership table (§5.4).
  2. Park and hide the local cursor *at the entry point*.
  3. Initialise the remote cursor model at the mapped entry position.
  4. Show a 200 ms edge glow (respecting reduced-motion).
  5. Start streaming.
- **RETURNING:** when the remote cursor model says the pointer is at the return edge and outward pressure crosses the threshold, unpark the cursor at the mapped position and send release-all for remote-owned keys *after* their physical key-ups (§5.4).
- **SUSPENDED** triggers: disconnect, BLE error, sleep, lock, secure desktop, secure input, radio off. Always performs safe release and restores the local cursor.

### 5.3 Remote cursor model (the key differentiator)
- **Absolute mode (iOS/iPadOS; Linux targets later):** we *own* the position in a 0..32767 space. Entry at height *y* on the PC maps to the same physical height on the phone's edge. Return is exact: the pointer reaches the edge and pressure fires. Clicks go through report 2 with zero motion. Orientation changes: re-map when the user rotates (manual toggle in v1; auto in v2 via companion).
- **Pessimistic dead-reckoning (Android and other relative-only targets):**
  - On entry, send an "edge slam" (large motion toward the entry edge) so the real cursor is pinned to a known edge.
  - Integrate deltas with a *lower-bound* gain so the estimate lags the real cursor toward the return edge and never reaches the edge before the real cursor does (BlueShare's principle **[V]**).
  - Re-sync whenever the estimate goes out of bounds: the real cursor is clamped at the screen edge, so extra counts are harmless.
  - Return requires extra outward push at the edge, which absorbs any remaining error.
- **Calibration wizard (per target, about 20 s):** sends known delta bursts and the user clicks the far edges. Fits a gain curve (Android applies acceleration). Saved per bonded device.
- **Feel matching:** scale so that 1 cm of desk movement gives a similar *visual angle* on both screens. This fixes "4K→1280p feels ~3× too fast" **[V]**. Includes a manual sensitivity slider.

### 5.4 Key ownership and stuck-key safety
- A table `owner[usage] ∈ {LOCAL, target_id}`, set at key-down, consumed at key-up. The **key-up always goes to the owner**, whatever the current state:
  - Shift held on PC → warp → release: the key-up is passed to the local OS, and the phone never sees Shift.
  - Key pressed on phone → return → release: the key-up is sent to the phone.
- The same table covers mouse buttons (the drag guard normally prevents this, but it is covered anyway).
- Filter OS auto-repeat; the target generates its own typematic repeat.
- **Warp hotkey hygiene:** the chord's own modifiers are never forwarded. On return, keys still held from the chord are released locally with synthetic key-ups only if the OS believes they are down.
- **Baseline report** on every subscribe or reconnect. While any key is held, re-send the full state every 100 ms to cover dropped notifications.
- **Release-all broadcast** (keyboard, mouse buttons, consumer) on: return, disconnect, sleep (`WM_POWERBROADCAST` / `NSWorkspaceWillSleep` / logind `PrepareForSleep`), lock, daemon shutdown, panic hook, and transport error.
- **Crash safety:**
  - Windows LL hooks fail *open* if the process hangs.
  - The cursor is restored on next launch if the last state wasn't LOCAL. Never use `SetSystemCursor` without a persisted restore marker.
  - The dongle releases all keys if the host heartbeat is missing for 300 ms.
  - When the process dies, the OS tears down the GATT server and the target releases keys on link loss.
- **Fuzz test:** 10⁶ random interleavings of key/button events, warps, disconnects and sleeps must leave zero keys held on every sink and on the local mock OS.

### 5.5 Scheduler (latency path)
- Capture threads only enqueue (lock-free SPSC ring). The engine runs on a dedicated high-priority thread (MMCSS "Pro Audio"/"Games" on Windows, QoS user-interactive on macOS, `SCHED_FIFO`-optional on Linux).
- Motion is **coalesced to the latest state** with sub-pixel remainders carried forward, so no motion is lost and none goes stale.
- At most 1–2 notifications are in flight per client. Send the next only after the platform signals completion (`NotifyValueAsync` result / `peripheralManagerIsReady(toUpdateSubscribers:)`).
- Keyboard and click reports jump the motion queue but are never reordered relative to each other. Motion is flushed *before* a click so the click lands where the user sees the cursor.
- Keep a steady cadence on iOS: acceleration depends on arrival rate **[R]**, and ~30 ms is reported stable **[R]**.
- Built-in **latency meter:** timestamp at capture → notify-complete, as a p50/p95 histogram in the doctor.

---

## 6. Platform backends: details and edge cases

### 6.1 Windows 10 2004+ / 11
- **Capture:**
  - `WH_MOUSE_LL` + `WH_KEYBOARD_LL` on a dedicated message-loop thread, for suppression.
  - Raw Input (`RIDEV_INPUTSINK`) for unaccelerated deltas and wheel.
  - Hide and park via `ClipCursor` to a 1×1 rect at the entry point, plus cursor hide.
- **Edge cases:**
  - Win+L and Ctrl+Alt+Del can't be blocked, so treat them as a SUSPEND trigger.
  - Secure desktop (UAC) and elevated foreground windows: optional signed `uiAccess` build.
  - Detect hook removal after a timeout and re-install it.
  - Drop injected events.
  - AltGr fake-LCtrl filtering.
  - Precision touchpads arrive as wheel messages with fractional deltas; accumulate them.
  - Mixed per-monitor DPI: be Per-Monitor-V2 aware.
  - RDP session: disable.
- **BLE:**
  - Probe `IsPeripheralRoleSupported` and `IsLowEnergySupported`.
  - Use one `GattServiceProvider` for HID plus Battery; don't publish DIS (use the system's).
  - `NotifyValueAsync(buffer, subscribedClient)` routes reports to a specific target.
  - Watch `SubscribedClientsChanged`.
  - Stop discoverable advertising outside the "Add device" window if all bonded targets are connected **[S]** (`StartAdvertising` needs Discoverable=true to start reliably **[V]**).
- **Dual-mode trap:** the target may list the PC twice. The wizard tells the user which entry to pick, and the doctor detects a Classic misbind.

### 6.2 macOS 13+
- **Capture:**
  - `CGEventTap` at the session level: needs **Input Monitoring** + **Accessibility** permissions, with an onboarding flow.
  - `CGAssociateMouseAndMouseCursorPosition(false)` + `CGDisplayHideCursor`. Hiding works only for the frontmost app unless the background-cursor workaround used by Synergy-family tools is applied **[K][S]**.
  - Read deltas from `kCGMouseEventDeltaX/Y`.
- **Edge cases:**
  - **Secure Event Input** (password fields, some terminals) blocks keyboard taps. Detect it (`IsSecureEventInputEnabled`) and SUSPEND with a toast.
  - Re-enable the tap on `kCGEventTapDisabledByTimeout` / `ByUserInput`.
  - Hot corners and Mission Control edges: use the corner dead-zone.
  - Fn/Globe is visible only as a flag.
  - Notch/menu-bar area on the top edge.
- **BLE:** `CBPeripheralManager`, **128-bit expanded UUIDs** for all SIG services, 16-bit characteristic UUIDs inside them **[R]**, encryption-required permissions, advertisement ≤31 bytes with a short name. Must ship as a signed and notarized `.app` with `NSBluetoothAlwaysUsageDescription`.
- **Same-iCloud trap:** a Mac signed into the same Apple ID as the iPhone may already "know" the phone and drop the keyboard **[R]**. The doctor detects this and shows the workaround.

### 6.3 Linux
- **Capture (in priority order):**
  1. **Wayland:** xdg-desktop-portal **InputCapture** + libei. Pointer barriers on edges are exactly our trigger, and the compositor owns release, which is a safety bonus. Needs GNOME 45/46+ or KDE 6.1+ **[V]**.
  2. **X11:** XInput2 raw events + `XGrabPointer`/`XGrabKeyboard`.
  3. **evdev fallback:** `/dev/input/event*` with `EVIOCGRAB` (needs the `input` group; works on any compositor and on a TTY). Edge detection then needs a compositor cursor query, or hotkey-only mode.
- **BLE:** `bluer` GATT application + `LEAdvertisement1` with Appearance 0x03C0/0x03C1/0x03C2 and the local name. Pairing agent with `KeyboardDisplay`/`NoInputNoOutput`. Possibly `--noplugin=input,hog` **[S]**. Polkit / `bluetooth` group setup. Ship as Flatpak + .deb/.rpm; Flatpak needs portal and BlueZ D-Bus permissions.
- **Edge cases:** missing portal (sway without InputCapture) → fall back with a clear message; multiple seats; adapter power changes from `rfkill`.

### 6.4 USB AOA transport (Android, v1.1)
- Uses AOA 2.0 `ACCESSORY_REGISTER_HID` / `SET_HID_REPORT_DESC` / `SEND_HID_EVENT` over endpoint 0. No ADB and no developer mode. The descriptor must be sent before events **[V]**. Proven by scrcpy `--otg` **[V]**.
- **Windows caveat:** the device can't be opened while another process (ADB) holds it, and libusb/WinUSB driver binding may be needed **[V]**.
- Benefits: about 1 ms latency, charges the phone, no radio limits. **Auto-switch:** BLE and USB carry the same session and target identity, so plugging in a cable upgrades silently.

### 6.5 Bridge dongle (v2)
- Firmware: ESP32-S3 / nRF52840 (BLE) or Pico 2 W (BLE + Classic via BTstack). Host link: USB CDC with framed reports + heartbeat.
- Solves:
  - Adapters without peripheral role.
  - Locked corporate Bluetooth.
  - The dual-mode Classic confusion, since the dongle has its own address.
  - Reconnect, since bonds live in the dongle and keep working with any computer you plug it into.
  - 7.5 ms intervals where the host allows them.
  - Multi-bond switching.
  - **USB-HID out** to wired targets (second PC, console, BIOS).
- Adds a hardware-in-the-loop test rig: a second board acts as a fake phone (BLE central) and measures end-to-end latency in CI.

---

## 7. Target profiles

| Profile | Pointer | Modifier remap | Scroll | Extras |
|---|---|---|---|---|
| iPhone | Absolute (needs AssistiveTouch) + relative clicks | Optional Ctrl↔Cmd swap, so Ctrl+C copies on iOS; Win→Cmd | Natural | Cmd+H home, Cmd+Space search, Globe key **[S]** |
| iPad | Absolute or relative (native pointer) | Same as iPhone | Natural | Trackpad passthrough (v2) |
| Android phone/tablet | Relative + pessimistic model | Win→Meta | Per user | AC Home/Back, Recents, screenshot, volume |
| Android TV | **D-pad mode** (default) or pointer | — | Wheel → D-pad | Select/Back/Home on mouse buttons, media keys |
| macOS target | Relative | Ctrl↔Cmd optional | Natural | — |
| Windows/Linux target | Relative | none | Classic | Hi-res wheel |

Target OS is **suggested** from bond metadata (device name, Apple manufacturer data) and confirmed by the user in the wizard.

---

## 8. Extra features that change the category
1. **Paste-as-typing:** type the clipboard as keystrokes using the *target's* layout table, with throttling and a cap (BlueShare caps at 5000 chars **[V]**). Works in fields that block paste. Never logged.
2. **Spatial layout canvas:** drag phone/tablet/TV tiles around your monitors and snap them to edge segments. Several targets at once.
3. **Command layer:** PC keyboard shortcuts that send phone actions (Home, Back, Recents, screenshot, lock, volume, media).
4. **Doctor:** adapter capability report, peripheral-role check, bond state per target, Classic-misbind detection, latency histogram, one-click packet-trace export for bug reports.
5. **Status overlay:** small on-screen pill while REMOTE showing the target name, link quality, and the target's Caps Lock state (from the LED output report).
6. **Optional companions (never required):** Android CDM app for auto-reconnect after PC restart (validated in 2 trials by windows-ble-hid **[V]**), exact cursor position, screen-off detection, clipboard sync.

---

## 9. Non-functional targets and test strategy
| Metric | Target |
|---|---|
| Added latency, USB AOA | p50 < 2 ms, p95 < 5 ms |
| Added latency, BLE | p50 ≤ 1 connection interval, p95 ≤ 2 intervals; no backlog ever (queue depth ≤ 2) |
| Idle CPU / RAM (daemon) | < 0.3% / < 25 MB |
| Streaming CPU | < 3% of one core |
| Stuck keys | 0 in 10⁶-event fuzz; 0 in 1,000 scripted warp/disconnect/sleep cycles on hardware |
| Reconnect after host reboot | Measured per target; ≥ 95% with dongle or companion; documented without |
| Accidental warps | < 1 per hour of scripted normal use (scrollbar, close-button, drag scenarios) |

Tests:
- `oc-engine` replay tests from recorded traces.
- Property-based tests for ownership.
- Golden-byte tests for every descriptor and report.
- Hardware-in-loop rig (fake phone + HID descriptor validator).
- Manual compatibility matrix per release: OS version × target OS version, including known iOS regressions.

---

## 10. Phased plan (each phase has exit criteria; don't skip ahead)

| Phase | Build | Exit criteria |
|---|---|---|
| **0: Feasibility spikes (≈1 week)** | Throwaway HOGP publishers on Win/mac/Linux. Pair Android 16, an older Android, iPhone, iPad, Android TV and a Mac. Test: composite vs split topology (Shift on iPhone), int16 relative, absolute pointer on iOS *and* Android, DIS duplicate on macOS, BlueZ plugin conflict, Windows advertising stop/restart, negotiated intervals. | Written compatibility matrix with go/no-go per cell. **Kill or pivot to dongle-first** if Windows/mac reconnect is unfixable. |
| **1: Core** | `oc-hid`, `oc-engine`, `loopback` sink, trace recorder/replayer, fuzz suite. | All engine tests green; ownership fuzz clean. |
| **2: Native BLE** | Three transports + console demo (square + "hello"). | Demo works on every target cell marked "go". |
| **3: Capture + safety** | Three capture backends, hotkey toggle, failsafe chord, all SUSPEND triggers, watchdog. | 1,000-cycle hardware soak with zero stuck keys and no lost local control. |
| **4: Edge engine** | Push-pressure warp, guards, park/hide, remote cursor models, calibration, feel-matching. | Accidental-warp and return-accuracy targets met. |
| **5: Product** | Daemon/UI split, tray, pairing wizard, doctor, profiles, media keys, overlay, installers (MSIX, notarized DMG, Flatpak/deb). | First-time setup under 2 minutes for a new user on each OS. |
| **6: Expansion** | AOA, paste-as-typing, TV mode, multi-target canvas, then dongle firmware and touchpad passthrough. | Per-feature criteria. |

---

## 11. Open risks
> Phase 0 hardware results (macOS 27 → iPhone): [docs/compat-matrix.md](docs/compat-matrix.md). Risk 1 is resolved for iPhone: no Shift stripping, and clicks work with the absolute→relative collection order. Risk 2 doesn't occur for macOS→iPhone (auto-reconnect 6/6).

1. **iOS composite keyboard+pointer behaviour** (Shift stripping, "hardware keyboard" classification). Mitigation: configurable topology; Phase 0 decides.
2. **Reconnect reliability on Windows and macOS without a companion.** Mitigation: long-lived daemon, wizard, dongle path.
3. **The macOS 128-bit UUID trick is undocumented** and Apple could close it. Mitigation: transport abstraction, so the dongle is a drop-in.
4. **Absolute pointer on Android** is unverified. Mitigation: pessimistic model by default.
5. **OS regressions** (for example iOS 26.4 AssistiveTouch). Mitigation: per-version quirk table shipped with releases.
6. **Store and enterprise policy:** input-monitoring permissions, Bluetooth policy blocks. Mitigation: open source, signed builds, clear permission docs.

---

## Sources
- windows-ble-hid: https://github.com/abhishek-raj/windows-ble-hid (README, DEVELOPMENT.md, issues)
- BlueShare: https://github.com/giagar5/BlueShare
- Mac_iPhone_touch (macOS UUID-form findings): https://github.com/Heresyouyou/Mac_iPhone_touch
- iphone-use (absolute pointer on iOS): https://github.com/xhoantran/iphone-use
- darwin-bt-remote (bonding/baseline-report notes, classic HID on macOS): https://github.com/isnotnick/darwin-bt-remote
- clak (Mac↔iPhone HOGP, iCloud caveat): https://github.com/sryo/clak
- Apple DTS, iOS apps can't publish HOGP: https://developer.apple.com/forums/thread/858265
- Apple DTS, iOS HID configuration / no CCCD subscribe: https://www.developer.apple.com/forums/thread/773065
- Composite Shift-stripping report: https://developer.apple.com/forums/thread/835175
- macOS gamepad / duplicate DIS: https://developer.apple.com/forums/thread/848602
- Apple BLE connection parameters (QA1931): https://developer.apple.com/library/archive/qa/qa1931/_index.html
- HOGP connection interval 11.25 ms: https://developer.apple.com/forums/thread/796428
- AssistiveTouch pointer devices: https://support.apple.com/en-ug/111775
- iOS 26.4.2 BLE mouse regression: https://developer.apple.com/forums/thread/825374
- Android advertising needs 0x1812: https://github.com/hoonsubin/BangleApps/pull/1
- BlueZ GattManager API: https://man.archlinux.org/man/org.bluez.GattManager.5.en
- BlueZ hog/input plugin conflict: https://spinics.net/lists/linux-bluetooth/msg103829.html
- AOA 2.0 HID: https://source.android.com/docs/core/interaction/accessories/aoa2
- scrcpy OTG: https://github.com/Genymobile/scrcpy/blob/master/doc/otg.md, Windows support PR https://github.com/Genymobile/scrcpy/pull/3011
- Android touch/pointer classification: https://source.android.com/docs/core/input/touch-devices
- Sony Android/Google TV Bluetooth mouse limits: https://www.sony.ca/en/electronics/support/articles/00186140
- Deskflow (libei/portal requirements): https://github.com/deskflow/deskflow, Wayland discussion https://github.com/deskflow/deskflow/discussions/7499
- Input Leap on Arch (GNOME 46 / KDE 6.1+): https://wiki.archlinux.org/title/Input_Leap
- lan-mouse: https://docs.rs/crate/lan-mouse/0.11.0/source/README.md
- DeskHop: https://github.com/hrvach/deskhop, https://hackaday.com/2023/12/26/building-a-better-keyboard-and-mouse-switch
