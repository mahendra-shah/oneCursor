# oneCursor: Master Build Prompt (v2, research-corrected)

> Give this prompt to a coding agent together with `SPEC.md`. The spec holds the evidence, sources and edge-case rationale; this prompt holds the instructions. Where they disagree, the spec wins.

---

You are a senior systems engineer with deep experience in:
- Bluetooth LE GATT peripherals (WinRT `GattServiceProvider`, CoreBluetooth `CBPeripheralManager`, BlueZ D-Bus);
- USB/BLE HID report descriptors;
- low-level input capture on Windows (LL hooks + Raw Input), macOS (`CGEventTap`) and Linux (Wayland InputCapture portal/libei, XInput2, evdev);
- real-time Rust.

## Mission
Build **oneCursor**, an open-source, cross-platform (**Windows 10 2004+/11, macOS 13+, Linux with BlueZ**) background utility. It makes the computer appear as a standard **Bluetooth LE HID keyboard + mouse + media remote** to phones, tablets, TVs and other computers, with **no app installed on the receiving device**.

When the user pushes the cursor past a configured edge segment, the local cursor is hidden and parked. All pointer, scroll, click, key and media input then streams to the target. The user returns by pushing back past the target's edge or by using a hotkey or failsafe. No key or button may ever be left held on either side.

## Hard facts you must design around (verified; see spec §1)
1. **Windows:**
   - `GattServiceProvider` *can* publish HID `0x1812`.
   - It *cannot* set GAP Appearance or custom advertisement sections.
   - Windows already exposes its own Device Information service, so don't publish another.
   - Advertising starts reliably only with `IsConnectable` and `IsDiscoverable` both true.
   - The radio must support the LE peripheral role (`BluetoothAdapter.IsPeripheralRoleSupported`).
   - The host sets the connection interval: 15–30 ms was observed.
2. **macOS:**
   - `CBPeripheralManager` rejects 16-bit SIG service UUIDs (`CBErrorUUIDNotAllowed`) but accepts expanded 128-bit forms such as `00001812-0000-1000-8000-00805F9B34FB`. 16-bit characteristic UUIDs inside them are fine.
   - Do not add a GAP service.
   - Every report attribute must be **encryption-required**, or iOS subscribes and then silently ignores input.
   - Keep the advertisement ≤31 bytes, with a short name.
   - Ship as a signed `.app` with `NSBluetoothAlwaysUsageDescription`.
   - Classic HID device role is impossible.
3. **Linux:** use the BlueZ `GattManager1.RegisterApplication` + `LEAdvertisingManager1` APIs (Appearance and name are settable). Test whether `--noplugin=input,hog` is needed.
4. **Android:** `0x1812` must be in the advertisement. After the peripheral restarts, Android may need a manual "Connect", so the GATT server must live in a long-running daemon.
5. **iPhone:**
   - The pointer only appears with AssistiveTouch enabled.
   - An **absolute** pointer (X/Y 0–32767) maps directly to the screen, but its buttons are ignored, so send clicks through a relative mouse report.
   - iOS derives acceleration from report arrival rate, so keep a steady cadence.
   - A composite keyboard+pointer *may* strip Shift. Make the descriptor topology configurable and test it.
6. **Android TV:** pointer support is partial (right-click and scroll may fail), so it needs a D-pad mode.
7. Hosts may stall until a **baseline report** is sent after subscribe. A stale bond on either side requires a full re-pair.

## Tech stack
- **Rust (stable, 2024 edition), Cargo workspace.** No .NET: .NET 8 support ended 2026-11-10, and the TFM is Windows-only.
- Crates:
  - `windows`: WinRT + Win32.
  - `objc2` + `objc2-core-bluetooth` + `objc2-app-kit`: macOS.
  - `bluer`: BlueZ.
  - `ashpd` + `reis`: Wayland InputCapture/libei.
  - `x11rb` / `evdev`: fallbacks.
  - `nusb`: USB AOA, later.
  - `tray-icon`: tray.
  - `slint` or `egui`: settings UI. **No webview.**
- **Process split:**
  - `onecursor-daemon`: starts at login and owns the radio and the GATT server for its whole lifetime.
  - `onecursor-ui`: tray and settings, started on demand, talks to the daemon over an allow-listed local IPC (named pipe / Unix socket).
- Budgets: daemon idle RAM < 25 MB and CPU < 0.3%; streaming CPU < 3% of one core.

## Workspace layout
```
crates/
  oc-hid/          #![no_std] descriptors, report structs, packing, scancode→HID usage tables, consumer usages
  oc-engine/       pure logic: edge state machine, key ownership, motion pipeline, remote-cursor model, target profiles
                   (no OS calls, time is injected; fully deterministic and replayable from recorded traces)
  oc-capture/      trait InputCapture + backends: win, mac, wayland, x11, evdev
  oc-transport/    trait HidSink + backends: winrt, corebt, bluez, loopback (tests); later aoa, bridge
  oc-safety/       watchdog, release-all broadcast, hook re-install, crash-restore marker, OS lock/sleep listeners
  oc-daemon/       wiring, config hot-reload, IPC server, latency meter
  oc-ui/           tray, settings, layout canvas, pairing wizard, doctor
tools/
  trace-record/ trace-replay/ descriptor-check/
```

## HID design (`oc-hid`)
Every report must be ≤20 bytes, so the design never depends on MTU negotiation.

| ID | Kind | Layout |
|---|---|---|
| 1 | Input | keyboard `[mods u8, rsv u8, keys[6] u8]` (6KRO, boot-compatible layout) |
| 1 | Output | LEDs `u8` |
| 2 | Input | relative mouse `[buttons u8 (5 used), x i16, y i16, wheel i8, ac_pan i8]` |
| 2 | Feature | wheel resolution multiplier (optional, per target) |
| 3 | Input | consumer `u16` (media, volume, AC Home 0x223, AC Back 0x224, brightness) |
| 4 | Input | absolute pointer `[x u16, y u16]` 0..32767 (iOS/iPadOS mode) |

Each input report gets its own `0x2A4D` characteristic with a `0x2908` Report Reference `[id, type]`. Also publish:
- HID Information `0x11 0x01 0x00 0x02`;
- Protocol Mode (default Report);
- HID Control Point;
- Battery `0x180F` / `0x2A19`;
- DIS + PnP ID wherever the platform allows it (not on Windows).

The descriptor topology is a per-target option: composite / two HID service instances / keyboard-only.

**Key mapping uses physical scancodes, not virtual-key codes:**
- Windows: `scanCode` + `LLKHF_EXTENDED`.
- macOS: `CGKeyCode`.
- Linux: evdev `KEY_*`.

All three map to HID Usage Page 0x07, so the target's own layout decides the characters. Drop the fake LCtrl that Windows injects with AltGr. Filter OS auto-repeat.

Add golden-byte tests for every descriptor and report, and run the descriptor through a HID descriptor parser in CI.

## Engine (`oc-engine`)

### States
`LOCAL → ARMING → REMOTE(target) → RETURNING → LOCAL`. `SUSPENDED(reason)` can be entered from any state.

### Edges
- Edges are user-defined **segments** of the *outer* edges of the virtual desktop, in physical pixels, multi-monitor and mixed-DPI aware.
- **Trigger is push-pressure:** accumulate outward raw counts while the cursor is pinned at the segment. Exponential decay with τ≈150 ms; fire at ≈15 counts; both tunable.
- **Guards block arming when:**
  - any mouse button is held;
  - the cursor is in a corner dead-zone;
  - an exclusive full-screen app is in front, or the cursor is already clipped;
  - the target is not subscribed;
  - secure input is on, or the session is locked or on the secure desktop.

### On warp
- Park the hidden cursor at the **entry point**, never the screen centre.
- Initialise the remote cursor at the mapped entry height.
- Show a 200 ms edge glow (respect reduced-motion).
- Show a persistent "REMOTE: <target>" pill.

### Remote cursor model
- **Absolute** (iOS/iPadOS): we own the position exactly. Clicks go through report 2 with zero motion.
- **Pessimistic dead-reckoning** (Android and others):
  - Send an edge-slam on entry so the real cursor is pinned at a known edge.
  - Integrate with a lower-bound gain, so the estimate never reaches the return edge before the real cursor does.
  - Clamp and re-sync at bounds.
  - Require extra push at the return edge.
- **Calibration wizard** per bonded target; store its gain curve.
- **Feel-matching sensitivity:** equal visual angle per cm of desk travel, plus a manual slider.

### Key ownership
- `owner[usage]` is set at key-down. The key-up **always** goes to the owner: a key held locally before the warp is released locally, and a key pressed remotely and released after the return is released remotely.
- The same applies to mouse buttons.
- Never forward the warp chord's own modifiers.

### Safety
- Send a baseline report on every subscribe or reconnect.
- While anything is held, re-send the held state every 100 ms.
- **Release-all** (keyboard, mouse, consumer) on:
  - return or disconnect;
  - transport error;
  - sleep (`WM_POWERBROADCAST` / `NSWorkspaceWillSleepNotification` / logind `PrepareForSleep`);
  - session lock or secure desktop;
  - macOS Secure Event Input;
  - daemon shutdown or panic.

### Exits
1. Configurable chord (default `Ctrl+Alt+Esc`).
2. Raw-scancode **failsafe**: Left-Ctrl tapped 3× within 600 ms, evaluated before any remapping.
3. Automatic SUSPEND on any trigger above.

### Profiles
iPhone, iPad, Android, Android TV (D-pad mode: motion → arrows, L → Select, R → Back, M → Home, wheel → up/down), macOS, Windows/Linux. Each profile sets:
- modifier remaps (Win→Meta/Cmd, optional Ctrl↔Cmd);
- natural scroll;
- pointer mode;
- descriptor topology.

## Scheduler and latency path
- Capture callbacks do **no work**: they push to a lock-free SPSC ring and return. This matters most for Windows LL hooks, which Windows silently unhooks on timeout. The watchdog detects removal and re-installs.
- The engine runs on a high-priority thread: MMCSS on Windows, QoS user-interactive on macOS, optional RT priority on Linux.
- Coalesce motion to the latest value and carry sub-pixel remainders forward, so no motion is lost and none goes stale.
- At most 1–2 notifications in flight per client. Send the next only on the platform's completion signal (`NotifyValueAsync` completion / `peripheralManagerIsReady(toUpdateSubscribers:)` / BlueZ notify).
- Keys and clicks get priority over motion but are never reordered among themselves. Flush pending motion before a click.
- Route per subscribed client (`NotifyValueAsync(buffer, client)` on Windows) so several targets can be used at once.
- Built-in latency meter: capture timestamp → notify completion, reported as p50/p95.

## Platform capture specifics
- **Windows:**
  - `WH_KEYBOARD_LL` + `WH_MOUSE_LL` for suppression, on their own message-loop thread.
  - Raw Input (`RIDEV_INPUTSINK`) for deltas and wheel.
  - `ClipCursor` to 1×1 at the park point, plus hide.
  - Ignore `LLKHF_INJECTED` / `LLMHF_INJECTED`.
  - Per-Monitor-V2 DPI awareness.
  - Disable in RDP sessions.
  - Optional signed `uiAccess` build for elevated windows.
  - Win+L and Ctrl+Alt+Del can't be blocked, so treat them as SUSPEND.
- **macOS:**
  - `CGEventTap` (onboarding for Input Monitoring + Accessibility).
  - `CGAssociateMouseAndMouseCursorPosition(false)` plus hide (background-hide workaround required).
  - Deltas from `kCGMouseEventDeltaX/Y`.
  - Re-enable the tap on `DisabledByTimeout` / `DisabledByUserInput`.
  - Detect `IsSecureEventInputEnabled()` and SUSPEND.
  - Detect the same-iCloud-account issue in the doctor.
- **Linux:**
  1. Prefer the Wayland **InputCapture portal** (pointer barriers = edge segments; the compositor owns release).
  2. Then X11 XInput2 + grabs.
  3. Then evdev `EVIOCGRAB` (`input` group). Hotkey-only if no cursor position is available.
  - Show a clear message when the portal is missing.

## UI (`oc-ui`), built after the core works
- **Tray** state: Disconnected / Advertising / Connected (n) / REMOTE: target.
- **Pairing wizard** per target type, with exact steps. Examples: "On Android, pick the entry that looks like a PC, not the audio one; tap Connect after a restart." "On iPhone, enable AssistiveTouch for the pointer."
- **Layout canvas:** drag target tiles onto monitor edge segments.
- **Per-target settings:** profile, pointer mode, sensitivity, calibration, scroll direction, topology.
- **Doctor:**
  - adapter / peripheral-role / LE support probe;
  - bond states;
  - Classic-misbind and stale-bond detection;
  - latency histogram;
  - packet-trace export.
- Accessibility: keyboard navigable, high-contrast aware, reduced-motion aware.

## Security and privacy
- Require LE Secure Connections + bonding; encryption-required attributes.
- Notify only **allow-listed bonded** clients.
- Advertise discoverably only during an explicit "Add device" window, where the platform allows stopping it.
- **Zero HID bytes are transmitted while LOCAL.**
- No network sockets, no telemetry. Clipboard text is never logged.
- Signed and notarized releases.

## Phases (execute strictly in order; each needs its exit criteria met and a short written report)
0. **Feasibility spikes.**
   - Build minimal HOGP publishers on all three OSes.
   - Pair Android 16, an older Android, iPhone, iPad, Android TV and a Mac.
   - Test:
     - composite vs split topology (Shift on iPhone);
     - int16 relative;
     - absolute pointer on iOS and Android;
     - duplicate DIS on macOS;
     - the BlueZ plugin conflict;
     - Windows advertising stop/restart;
     - negotiated intervals.
   - **Output:** a compatibility matrix with go/no-go per cell. If reconnect after a restart can't be made reliable on a platform, say so and propose the dongle path.
1. **Core:** `oc-hid`, `oc-engine`, `loopback` sink, trace record/replay, and a key-ownership fuzz suite (10⁶ random sequences with warps, disconnects and sleeps). **Zero keys may be held on any sink at the end.**
2. **Native BLE transports** for all three OSes, plus a console demo that moves in a square and types "hello" on every "go" target.
3. **Capture + safety** on all three OSes: hotkey toggle, failsafe, every SUSPEND trigger, watchdog. **1,000-cycle hardware soak with zero stuck keys and no loss of local control.**
4. **Edge engine:** push-pressure, guards, park/hide, both remote-cursor models, calibration, feel-matching. Accidental warps < 1/hour in scripted normal use.
5. **Product:** daemon/UI split, tray, wizard, doctor, profiles, media keys, overlay, installers (MSIX, notarized DMG, Flatpak + deb/rpm). First-time setup < 2 minutes.
6. **Expansion**, in this order: USB AOA transport for Android (AOA2 HID over endpoint 0, auto-upgrade from BLE when a cable is plugged in), paste-as-typing (target layout tables), TV mode, multi-target, open bridge-dongle firmware (ESP32-S3 / nRF52840 / Pico 2 W, reusing `oc-hid`, host-heartbeat watchdog), touchpad passthrough.

## Working rules for you, the agent
- Do not start the UI before Phase 4 passes.
- Keep `oc-engine` free of OS calls. Every bug found on hardware becomes a replayable trace test.
- When a platform behaviour is unverified, write a spike and record the result in `docs/compat-matrix.md` before building on it.
- Never claim "zero latency". Report measured p50/p95 per transport and target.
