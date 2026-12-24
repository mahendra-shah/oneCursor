# oneCursor compatibility matrix

Hardware results from real devices. Every cell links back to an observation, not an assumption.
Spec context: [SPEC.md](../SPEC.md) §1 (research) and §10 (Phase 0 exit criteria).

## Test rig

| Role | Device |
|---|---|
| Host | MacBook (Apple Silicon, BCM4387 Bluetooth, LE peripheral role), **macOS 27.2.1**, single 2056×1329 display |
| Target | iPhone (iOS, AssistiveTouch on), paired via Settings › Bluetooth |
| Build | oneCursor 0.1.0 MVP, signed with a stable Apple Development identity |

## Results: macOS host → iPhone (2026-11-29)

| # | Question (research risk) | Result | Evidence |
|---|---|---|---|
| 1 | Does macOS 27 still let an app publish HID 0x1812 via CoreBluetooth? | ✅ **Yes**, with the 128-bit expanded UUID | `service added: hid ✓`, plus DIS 0x180A and Battery 0x180F, then `advertising ✓` |
| 2 | Is a 2908 Report Reference descriptor accepted on macOS? | ✅ Yes | No `characteristic build FAILED`; iOS subscribed per report |
| 3 | Does iPhone pair and bind the HID profile? | ✅ Yes, ~6 s from pairing to subscription | Reads: DIS → HID info → report map; subscribes keyboard, mouse, consumer, battery; writes the LED output report |
| 4 | Does a composite keyboard+mouse strip Shift on iPhone? ([R] Apple forum 835175) | ✅ **No.** `Hello oneCursor!` typed exactly | User confirmed capitals and `!` correct |
| 5 | Mouse on iPhone | ✅ Works with AssistiveTouch on (as researched) | Square demo and live pointer |
| 6 | Reconnect after peripheral restart (the #1 failure for Windows→Android) | ✅ **Automatic, 0.6–0.9 s, 6/6 restarts**, no user action | `link READY` 0.65–0.9 s after every relaunch |
| 7 | Report-map change on an already-bonded iPhone | ✅ Picked up without re-pairing | New `abs_input` subscribed right after relaunch |
| 8 | Absolute pointer on iOS ([R] iphone-use) | ✅ Works: 0..32767 maps to the full screen | Entry height carried over; exact return; height mapped back |
| 9 | Relative-mode return | ⚠️ Works but felt laggy ("jetlag") | The pessimistic estimate overshoots on a 393-pt-wide screen. **Fixed by absolute mode (#8)** |
| 10 | Pointer smoothness | ⚠️→✅ Jumpy at a 15 ms burst cadence (28 "busy" back-pressure events in ~2,000 reports); **smooth on a phase-locked 30 ms grid** | User A/B; matches the research note that iOS derives acceleration from report arrival rate |
| 11 | Scroll, typing, media keys | ✅ All work; scroll needed flipping to match macOS natural scrolling (now the default) | User confirmed |
| 11a | **Clicks with absolute pointer** | ❌→✅ First layout (relative mouse *before* absolute, 7-byte 5-button relative report): button reports were sent and iOS ignored every one. **Fixed** by the layout two independent Mac→iPhone projects verified: keyboard → **absolute pointer → compact 4-byte relative mouse** → consumer (iOS parses collections in order). A click is sent as an absolute report carrying the buttons, then a relative `[buttons,0,0,0]` | Log showed `click: buttons 0b00001` going out with no effect. After the change, tap-to-click, press-click and drag all work |
| 11b | Tap-to-click timing | ✅ Every click is held ≥ 80 ms on the wire (trackpad taps produce down/up a few ms apart) | Scheduler test `tap_to_click_is_held_long_enough` |
| 11c | Drag with absolute pointer | ✅ Sent as relative motion with the button held (absolute and relative together would move iOS twice); no edge return mid-drag | User confirmed drag-select works |
| 11d | Mac trackpad gestures while on the iPhone (Spaces swipe, Mission Control, pinch) | ❌→✅ Leaked to the Mac until the tap captured all event types; gesture types (18–20, 29–34, 37) are now swallowed only while REMOTE | User confirmed the Mac ignores them; stats show thousands of gesture events blocked |
| 12 | Edge push, cursor park/hide, Ctrl+Option+W, failsafe | ✅ Crossing both ways; Mac cursor hidden/frozen while remote | User confirmed; log shows Edge and Hotkey transitions |
| 13 | Throughput | ✅ Negotiated update size 512 B (reports are ≤8 B) | `max update 512 B` |

### Host-side gotchas found while testing (real, now handled or documented)
- **Secure input blocks key capture.** `IsSecureEventInputEnabled()` was true because of a pending keychain dialog (`SecurityAgent`). oneCursor returns to LOCAL whenever secure input is on, so keys can't leak into a local password field.
- **Ad-hoc signing breaks permissions on every rebuild.** TCC ties Accessibility and Input Monitoring to the code signature. The fix is to sign with a stable identity (`scripts/bundle-macos.sh` does this by default). After switching identity once: `tccutil reset Accessibility dev.onecursor.oneCursor` and `tccutil reset ListenEvent dev.onecursor.oneCursor`, then grant again.
- **An active (filtering) event tap needs Accessibility _and_ Input Monitoring.** Input Monitoring alone still returns NULL from `CGEventTapCreate`.
- **Launch through LaunchServices (`open`)**, so permissions attach to oneCursor and not to the terminal or VS Code.

## Not yet tested
| Target / host | Status |
|---|---|
| macOS → iPad, Android phone/tablet, Android TV, another Mac/PC | Next. Android/TV use `--pointer rel` until absolute is verified there |
| Windows host (WinRT `GattServiceProvider`) | Backend not written yet (spec §6.1) |
| Linux host (BlueZ) | Backend not written yet (spec §6.3) |
| iPhone landscape orientation in absolute mode | Needs `--remote-size 852x393` or auto-rotation (companion, v2) |
| Same-iCloud-account Mac/iPhone quirk ([R] clak) | Not hit on this rig |
| Multi-display host | Engine logic is unit-tested; not yet tested on hardware |

## Results: macOS host → Android TV (Airtel Xstream Box, Android TV 9) — 2026-11-29

| # | Question | Result | Evidence |
|---|---|---|---|
| T1 | Does the TV's *Remotes & Accessories › Add accessory* list oneCursor? | ❌ **No** | User searched; oneCursor never listed |
| T2 | Why | The TvSettings pairing list filters on **Bluetooth Class of Device**: `majorDeviceClass == PERIPHERAL` and minor class ∈ {pointing, keyboard, joystick, gamepad, remote} (`InputDeviceCriteria.java`, identical on main and android-9.0.0_r1). It does not look at the advertised HID UUID. A Mac reports class *Computer*, and CoreBluetooth only lets apps advertise a local name + service UUIDs — no Appearance, no class override. | AOSP TvSettings source (`BluetoothDeviceCriteria`, `InputDeviceCriteria`, `BluetoothScanner` uses classic `startDiscovery()`) |
| T3 | Consequence | A **macOS host cannot be paired from Android TV's own UI.** Not a oneCursor bug; the iPhone path is unaffected (iOS does not filter by class). | — |

Ways around it (in order of robustness):
1. **Bridge dongle** (spec §6.5): an ESP32-S3 / nRF52840 board advertises a real HID Appearance and keyboard/mouse class → shows up in *Add accessory* on every Android TV. Same oneCursor app drives it over USB.
2. **Linux host** (BlueZ can set Appearance) — works once the Linux backend exists. Windows has the same limitation as macOS.
3. **One-time pairing via ADB** on the TV (developer options) — experimental; the bond would persist afterwards.

## Results: oneCursor menu-bar app, macOS 27 → iPhone (2026-11-29, product round)

| # | Question | Result | Evidence |
|---|---|---|---|
| P1 | Several devices with per-device edge, type and settings | ✅ Registry + per-device routing; new-device dialog; menu edits persist across restarts | Config file; user changed TV→iPhone and Top→Right from the menu |
| P2 | Crossing feedback | ✅ 5 animations (Portal Glow default), sound, Force Touch haptic all confirmed | User checked each style via Preview and on real crossings |
| P3 | `Ctrl+Option+N` jump, Open at login, install to /Applications | ✅ All work; permissions carried over to /Applications (same signature + bundle id) | User confirmed; log shows `input capture on` from /Applications |
| P4 | **Mac Bluetooth off→on (toggle or sleep/wake)** | ❌→✅ **Bug:** services were not republished after `poweredOn`, so a connecting iPhone saw "a Mac with no keyboard" → *"not supported"*, and iOS dropped the accessory. **Fix:** tear down on off/reset, republish on power-on. Verified: iPhone back in 5.8 s with no action | Log: `poweredOff` → `iPhone disconnected` → `poweredOn` → services added → `iPhone connected — ready` |
| P5 | Advertisement size after the rename | ⚠️→✅ "oneCursor" + 128-bit UUID = 32 bytes (> 31). Now the 16-bit HID UUID (28 bytes); falls back to 128-bit + 8-char name if macOS refuses | macOS accepted the 16-bit form; fresh pairing and recovery used it |
| P6 | How iOS names the accessory | iPhone lists it under **the Mac's own name**, never "oneCursor". With the same Apple ID, AssistiveTouch also shows the Mac as "Connected" via the iCloud/Continuity link, unrelated to the keyboard pairing | User observation; an iPhone restart cleared iOS's stale accessory state |
| P7 | Event-tap timeout | ⚠️→✅ macOS disabled the tap once (re-enabled automatically). Cause: feedback (window, sound, haptic) ran inside the tap callback; now deferred to the next run-loop turn | Log line `event tap was disabled by macOS (timeout)`; none since the change |
| P8 | Crossing animations ported from the HTML playground (`edgewrap_cursor_transition_playground.html`) | ✅ All 5 styles match the playground; colour and size settings work; proximity glow works; crossing stays smooth | User comparison; 17 crossings with 0 event-tap timeouts; 0 % CPU idle |
| P9 | Memory | ⚠️→✅ Footprint 74 MB after animations → **18–21 MB**: overlay windows (their IOSurface backing buffers) are closed after 3 s idle and recreated on demand. Fresh launch: 14 MB | `footprint`: 58 MB → 18 MB after idle in `onecursor bench-fx` |
| P10 | CPU while animating (worst case: back-to-back crossings) | CPU shadow-blur convolution was the top cost → replaced by a 3-pass glow stack (no visible change per user); tight per-effect redraw boxes. Sonar 12.1% → 8.9%, Membrane 8.3% → 6.5% of one core *while on screen*; a real crossing animates < 1 s | `bench-fx <style>`; `sample` profile showed `vConvolveCore` + `CA::Transaction::commit` |
| P11 | CPU while controlling a device | Send timer polled every 2 ms. Now sleeps until the scheduler's next due report (`Scheduler::next_due`; equivalence-tested against 1 ms polling): **3.2–3.9% → 1.5–2.0% CPU, ~510 → 10–14 wakeups/s**, feel unchanged | Per-session log lines (`session: … CPU …, wakeups/s`), 2 sessions each, user confirmed feel |
| P12 | Latency, input → report handed to Bluetooth (per-session p50/p95 in the log and Diagnostics) | **Pointer: p50 25 ms, p95 57–58 ms.** Pointer motion goes out on the 30 ms grid. The figure is taken from the *oldest* input in each batch, so p50 sits near the full 30 ms and p95 means one slot was missed. **Keys and clicks: p50 0 ms** (sent at once). Their p95 of 77 ms is a tap release waiting out the deliberate 80 ms minimum hold iOS needs to register a click, not a delay. The radio adds about 1 connection interval (≈15–30 ms) on top, so end to end the pointer is about 40–55 ms typical | 1 full session (21.8 s, n=147 motion, 8 key/click) + 3 short ones, all p50 25 ms |
| P13 | Two menu-bar icons | ❌→✅ A development build and the installed app were both running: two icons, two keyboard taps, two Bluetooth advertisers. Now one copy at a time (a lock in the settings folder, released by the OS when the process ends) | Forced second launch (`open -n`) logs "already running" and exits; one process left |
| P14 | Shared edges and chaining | Engine and settings done: devices can cover part of an edge (halves, thirds) and sit beside an iPhone/iPad. Hops between devices release everything held on the device left behind. Unit-tested (spans, hop and return, partial spans, releases, relative child) and covered by the 4,000-case property test with two chained devices; hardware check pending | `cargo test`: 86 tests pass |
| P15 | Opening the app shows a window | Was menu-bar only, so opening it from Finder did nothing visible. Now a native Arrange window (Instrument design): displays and devices to scale, drag-to-place with snapping (shares an occupied edge, chains beside iPhone/iPad, never the side facing back), inspector, Feedback and General pages. Opens on launch and on reopen, on the current Space; not at login. Dock icon only while open. Verified on this Mac: launch, reopen, second copy, close button, six rendered states. Memory: 14 MB menu bar only, 27 MB window open, ≤ 52 MB after 30–150 page switches (no growth = no leak), 32 MB after closing | `cargo test`: 94 tests pass; `ONECURSOR_SNAPSHOT` probe |
| P16 | Window as designed, logo, memory | All five pages of design/instrument.html built natively on one custom-drawn "sheet" view (stat cards, grouped rows, amber switches, selects, segments, swatches, slider, key chips, steps, animation cards). General shows measured memory at launch, idle/controlling CPU, latency p50 and live permission status; sidebar meter adds live CPU. New mark (a pointer cut by the screen edge, far half amber) drawn by one module for the app icon, sidebar and menu-bar states. Memory was 160–335 MB with the window maximised: views were backed by 16-bit float buffers on the XDR display and the whole canvas repainted on every mouse move. Now an sRGB window (8-bit buffers, checked with `vmmap`), rulers/status repaint alone, the dragged device moves as a small view, hidden pages release buffers: ~46 MB open at default size, ≤ 57 MB in heavy use, 80–120 MB maximised while dragging, ~31 MB after closing | `cargo test`: 94 pass; `vmmap` buffer formats; probe at 60 fps |
| P17 | Android phone (Redmi 13C 5G) | Never used the BLE HID service: bluetoothd logs show it pairs over classic (SSP, isDerivedFromLE:0) even from the "oneCursor" LE entry, then finds no HID in SDP. Fix: oneCursor publishes a classic HID SDP record (0x1124) and opens HIDP control 0x11 + interrupt 0x13 from the Mac the moment the phone links (phone-opened channels hit macOS HID host config timeouts). Verified: pointer, taps, typing on the Redmi; reconnect from the Mac with stale-attempt expiry. Also: per-device report layout (absolute map made Android ignore the mouse), device names from CoreBluetooth, subscription resync | Hardware, 2026-11-30 |

Lessons for the Windows/Linux backends: always handle the radio going away (republish on power-on); keep everything slow out of the input-hook callback; tell users which name the host will display.

## Windows host: Phase 0 spikes (2026-12-16)

Rig: Windows 11 laptop, Intel Wireless Bluetooth (LE peripheral role, LE Secure Connections), one 1920×1080 display at 100 %, precision touchpad. Checked without a phone; device results follow below once tested.

| # | Question | Result | Evidence |
|---|---|---|---|
| W1 | Can this adapter publish HID 0x1812 through WinRT `GattServiceProvider`? | ✅ Yes | Service and every characteristic created with `BluetoothError::Success` |
| W2 | Advertising start | ✅ `Aborted` once, then `Started`, within 0.1 s (same as windows-ble-hid documents) | `AdvertisementStatusChanged` |
| W3 | A report map with no static value, answered per device from `ReadRequested` (iPhone/iPad absolute layout, others plain) | ✅ Accepted by Windows; per-device answers still to be seen with a phone | Characteristic created; handler registered |
| W4 | Does the low-level mouse hook report positions past a screen edge? | ✅ **Yes, unclamped**: pushing right at x = 1919 reports x = 1924–1926 while `GetCursorPos` stays 1919 (left edge: −4…−6). Movement is `hook point − GetCursorPos`, which also works while the cursor is parked | Injected relative moves, log-only hook |
| W5 | Crossing, park and hide, input swallowed, Left Ctrl ×3 back | ✅ Cursor parks 2 px inside the edge and every system cursor shape is blank; moves are swallowed (cursor stays put); failsafe returns and the shapes come back | Scripted run against a test-only always-connected device; cursor mask read back with `GetIconInfo` |
| W6 | Input hooks on a thread sleeping in `MsgWaitForMultipleObjectsEx` (with a high-resolution timer for report slots) | ✅ Every event delivered (20/20) | Injected moves in a test build |
| W7 | Footprint | 16.6 MB in the tray, 0.85 MB executable | Task Manager figure, release build |

## Windows host: before the Store (2026-12-24)

Same laptop. Scripted runs against the built-in fake device; no phone was at hand, so W3 and everything on a real device since the Bluetooth part was rewritten is still to be checked.

| # | Question | Result | Evidence |
|---|---|---|---|
| W8 | Rewritten Bluetooth thread publishes on the real adapter | ✅ Published in 0.05 s, advertising in 0.17 s | Log of the installed release build |
| W9 | Cross, park, Left Ctrl ×3 back | ✅ | Cursor position and shape read back at every step |
| W10 | The program is killed while the pointer is on a device | ✅ The helper process puts the pointer's shapes back and ends | Forced kill, then the arrow read back with `GetIconInfo` |
| W11 | Screen reader access | ✅ All controls listed, toggled and pressed through UI Automation | PowerShell `UIAutomationClient`; Narrator itself not tried |

## Windows host: see its screen (2026-12-24)

Same laptop, optimised build. The "other device" was a browser on the same PC, and a scripted wireless-display sender on the same PC, which uses the network kind of Miracast that Windows PCs use, not the Wi-Fi Direct of phones. No second computer or phone was at hand, so Safari, Linux, a real phone, Wi-Fi Direct and the firewall question are still to be checked.

| # | Question | Result | Evidence |
|---|---|---|---|
| W12 | Share from Chrome and Edge through the certificate warning | ✅ Exact colours, about 30 pictures/s at 2376×1274 | Test pattern read back from the window |
| W13 | Delay from the other screen to this one, network left out | Median 84 ms (Chrome), 112 ms (Edge), 127 ms (JPEG fallback), 357 ms (video-element path that Safari and Firefox take) | A clock coded into the test pattern |
| W14 | From agreeing in the browser to the first picture | About 2.5 s | Page timings, Chrome just started |
| W15 | Share from Firefox | ✅ H.264, starts and stops | Playwright build of Firefox |
| W16 | Wireless display from an ordinary desktop program | ✅ Works with no view once the event handlers are set. **One session per process, ever**, so the receiver is a helper process | Second session in one process never gets a device; with the helper every reopening works |
| W17 | The sender ends politely, or vanishes | ✅ The window says so at once, or within about 5 s | Scripted sender, stopped or killed |
| W18 | Two screens at once, turning, full screen, closing or quitting while live | ✅ Nothing left running | Scripted runs |
| W19 | Controlling a device while its screen is live, from the button, a click on the picture, and full screen | ✅ The picture goes on, and Back returns | Scripted runs with the built-in fake device |
| W20 | Processor and memory while a screen is live and never still | Browser way at 2376×1274: 1 to 1.5 cores (decoded in software), 125 MB. Wireless at 1280×720: a quarter of a core, 125 MB more in the helper. Steady over 75 s, freed on closing | Per-thread times; private memory |
| W21 | iPhone and iPad | ❌ Only AirPlay, whose protection has no published specification | Not built |
