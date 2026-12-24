# Putting the app in the Microsoft Store

Everything to type into Partner Center, in the order it asks. Text in boxes can be copied as it is.
The name is **oneCursor**. If the Store makes you take another one (section 1), replace it everywhere below.

## 1. Reserve the name

partner.microsoft.com/dashboard › Apps and games › **New product** › **MSIX or PWA app** › type the name › **Check availability** › **Reserve product name**.

**Do this before anything else.** Another company, BEE THE TECH, already sells "OneCursor" in the Store for the same purpose (ID 9NQZFN1N0VTR). Store names must be unique, so expect "already in use", unless you reserved the name earlier. Then either:

- reserve a different name and use it in the command in section 2; the app, package and pictures all follow it, or
- if you hold a trademark or other legal right to the name, contact Microsoft from the same page.

## 2. Build the upload file

Open your app › **Product management › Product identity**. Copy the three values exactly:

| In Partner Center | Goes to |
|---|---|
| Package/Identity/Name | `-IdentityName` |
| Package/Identity/Publisher | `-Publisher` |
| Package/Properties/PublisherDisplayName | `-PublisherName` |

In PowerShell, in the project folder (one line):

```powershell
powershell -ExecutionPolicy Bypass -File packaging\windows\build-store.ps1 -Name "oneCursor" -IdentityName "PASTE" -Publisher "CN=PASTE" -PublisherName "PASTE" -Screenshots
```

Result: `target\store\out\oneCursor_1.0.0.0.msixupload`. You need no certificate; the Store signs it.
The pictures in `packaging\windows\listing\screenshots` are made again with the final name.

## 3. Try the package on your PC

```powershell
powershell -ExecutionPolicy Bypass -File packaging\windows\test-package.ps1
```

Say yes to the administrator question. It runs Microsoft's own check, then installs the package. Quit the old copy (icon near the clock › Quit), start the new one from the Start menu, and go through the list in section 9. Undo with `test-package.ps1 -Remove`.

A warning that the program file is not signed is expected and does not stop the Store.

## 4. Pricing and availability

| Field | Answer |
|---|---|
| Markets | All |
| Audience | Public |
| Discoverability | Available and discoverable |
| Base price | Free |
| Free trial | No |

## 5. Properties

| Field | Answer |
|---|---|
| Category | Utilities + tools |
| Secondary category | Productivity |
| Does it access, collect or transmit personal information? | Yes (typed text passes to the user's own device; a screen the user chooses to share is shown on this PC) |
| Privacy policy URL | https://mahendra-shah.github.io/oneCursor/privacy.html |
| Website | https://mahendra-shah.github.io/oneCursor/ |
| Support contact | https://github.com/mahendra-shah/oneCursor/issues |
| Accessibility declaration | Leave off. It is built for keyboard, high contrast and screen readers, but Narrator itself has not been tried |
| Generative AI, pen, purchases | No |
| System requirements, minimum | Bluetooth, keyboard, mouse |

Open the privacy link in a browser before you submit: the Store refuses a dead one.

## 6. Age ratings

Choose the type for utilities and tools (not a game). Answer **No** to every question: violence, fear, sexual content, language, drugs, gambling, sharing with other users, location, purchases, web browsing. Expected: 3+ / Everyone.

## 7. Packages

Drop in the `.msixupload` file. Leave only **Windows 10/11 Desktop** ticked.

## 8. Store listing (English, United States)

**Product name:** oneCursor

**Short description**

```
Use this PC's keyboard and mouse on your iPhone, iPad, Android phone or another computer, and see a computer's screen here too. Nothing to install on the other device.
```

**Description**

```
NEEDS: a PC whose Bluetooth adapter supports the "LE peripheral role". Many recent built-in adapters do; Bluetooth 4 USB sticks usually don't. The app checks your PC when it starts and tells you.

One keyboard and mouse for the devices on your desk. Push the pointer past the edge of your PC's screen, and it goes on to your phone, tablet or other computer. Type there, click, scroll, then push back.

The other device needs no app and no account. Your PC looks like a Bluetooth keyboard and mouse to it, so you pair it once in its Bluetooth settings.

HOW IT WORKS
1. Add a device: pair it with this PC from its own Bluetooth settings.
2. Arrange: drag it to the side of your screen where it really sits.
3. Cross: push the pointer through its coloured line. Push back to return, or press the left Ctrl key three times.

WHAT YOU CAN DO
- See the screen of another computer, or of many Android phones, in a window on this PC while you control it
- Place several devices around your screen, share a side between two, or put one behind another
- Jump to a device with Ctrl+Alt+1 to 9, and back
- Type text you copied on the PC on the device
- Set pointer speed and scrolling for each device
- Save layouts for home and work
- Pause at any time

WORKS WITH
- iPhone and iPad with iOS or iPadOS 14 or later. An iPhone shows a pointer when AssistiveTouch is on (Settings, Accessibility, Touch)
- Android 12 or later, on phones that accept a Bluetooth Low Energy keyboard. Some models don't
- Other computers with Bluetooth

SEEING ITS SCREEN
- Windows, Mac, Linux or Chromebook: open a page in its browser (the app shows the address, or types it there for you), then agree to share. Both must be on the same network
- Android phones with Smart View, Cast to a wireless display or similar, such as many Samsung and Xiaomi models: choose this PC there. Google Pixel phones can't. This PC needs Wi-Fi that supports wireless displays
- iPhone and iPad: not possible. You control them while looking at them
- Films with copy protection stay black

GOOD TO KNOW
- It can't copy text or files back from the other device
- Android TV and Google TV are not supported yet
- Windows doesn't let it work while a program run as administrator is in front

PRIVATE
What you type goes straight to your own device over encrypted Bluetooth. A screen you share comes straight to this PC over your own network, encrypted, and is only shown. Nothing is recorded. The app never connects to the internet. Free and open source, with no ads and no purchases.
```

**Product features** (one per line)

```
Move from your PC to your phone, tablet or other computer by pushing the pointer past the screen edge
Nothing to install on the other device: it sees a Bluetooth keyboard and mouse
See another computer's or many an Android phone's screen in a window while you control it
Several devices at once, arranged on screen the way they sit on your desk
Jump to any device with a keyboard shortcut
Pointer speed and scroll direction for each device
Saved layouts for home, work and travel
Types text copied on the PC on the other device
Light, dark and high contrast looks, and larger text
The whole window can be used with the keyboard
No account, nothing sent over the internet, no ads
```

**Screenshots:** the seven pictures in `packaging\windows\listing\screenshots`, in number order. Captions:

```
1  Drag each device to the side of your screen where it really sits
2  Everything about a device in one place
3  Adding a device: clear steps, nothing to install on it
4  Choose how a crossing looks and sounds
5  Light, dark or high contrast
6  Shortcuts, and a way back that always works
7  See the other computer's screen in a window while you control it
```

**Store logo (1:1 app tile icon):** `packaging\windows\listing\store-logo-300x300.png`

**Search terms**

```
bluetooth keyboard
bluetooth mouse
share keyboard and mouse
keyboard for phone
keyboard for tablet
screen mirroring
KVM
```

**Additional system requirements, minimum**

```
Bluetooth adapter that supports the Bluetooth LE peripheral role
```

**Copyright and trademark info**

```
© 2026 Mahendra Shah. iPhone and iPad are trademarks of Apple Inc. Android is a trademark of Google LLC. Not affiliated with or endorsed by Apple or Google.
```

**Additional license terms**

```
https://github.com/mahendra-shah/oneCursor/blob/main/LICENSE
```

**Developed by:** your publisher name. **What's new:** leave empty the first time.

## 9. Before you press Submit: try with real devices

Done with the installed package from section 3. If a line fails, don't submit yet.

- [ ] First start shows the welcome; **Get started** turns the bottom-left status to Ready within half a minute
- [ ] iPhone: pair, cross, move, click, scroll, type, come back by pushing and with Ctrl three times
- [ ] iPhone: three-finger swipe up goes Home (set these swipes to Nothing in Windows' touchpad settings first)
- [ ] Android phone: pairs **and** shows Connected. If it doesn't, change the Android lines in the description
- [ ] Mac: pairs, cross, type
- [ ] Linux computer: pairs, cross, type
- [ ] **See its screen**, other computer: on **Arrange** choose it, press **See its screen**, open the address in its browser. If Windows asks about the firewall here, allow it. The page must open there, past the browser's warning. **If it doesn't open, don't submit yet**
- [ ] The same: share the whole screen. The picture appears here; **Control it** works while you watch; closing the window ends the sharing there
- [ ] The same with **It's a Windows PC** (or Mac, Linux): oneCursor opens the page there by itself
- [ ] A Windows PC with **Use Win+K instead**: this PC is in its list, and the picture arrives
- [ ] An Android phone with Smart View or similar: this PC is in its list, and the picture arrives with sound. If it doesn't, take the Android line out of the description
- [ ] Turn Bluetooth off and on in Windows: the phone comes back by itself
- [ ] Close the lid or let the PC sleep, wake it: the phone comes back
- [ ] Restart the PC with **Start with Windows** on: the app is near the clock, the phone comes back
- [ ] Quit while on the device: the PC's pointer is normal again
- [ ] In a full-screen game, pushing at the edge stays in the game
- [ ] Settings › **Start with Windows** switches on and stays on
- [ ] Help: **Log**, **Open-source licences**, **Diagnostics** and **Privacy policy** all open
- [ ] A second PC, if you can, best with Windows 10

## 10. Submission options

**Publishing hold:** "Don't publish until I select Publish now", so that you choose the moment.

**Restricted capability, why `runFullTrust`:**

```
This is a classic Win32 desktop app (Rust) packaged as MSIX, so its process runs at medium integrity. It needs full trust to (1) read mouse and keyboard input with the documented SetWindowsHookEx API (WH_MOUSE_LL, WH_KEYBOARD_LL), so the user can move the pointer past the screen edge and control their own paired phone, tablet or PC, (2) hide and restore the pointer while another device is being controlled, and (3) show a notification area icon. If the user presses Ctrl+Alt+V on the other device, the app reads the clipboard text at that moment and types it there. Input and clipboard text are sent only to the Bluetooth LE device the user has paired. They are never stored or logged. (4) If the user opens "See its screen", the app shows the other device's screen in a window: it receives the picture over the local network, from the user's own browser page or through Windows' wireless display receiver (Windows.Media.Miracast). The manifest's firewall rule is for this. It listens only while such a window is open and connects to nothing on the internet. The app needs no administrator rights, and installs no driver or service.
```

**Notes for certification:**

```
No account or login is needed. The app uses no internet. Only "See its screen" (optional, below) uses the local network.

WHAT IT DOES: makes this PC act as a Bluetooth keyboard and mouse for the user's own phone, tablet or computer.

YOU NEED: a PC whose Bluetooth adapter supports the Bluetooth LE peripheral role, and an iPhone or iPad. No app is needed on the second device.

STEPS
1. Start the app and press Get started. The status at the bottom left becomes Ready.
2. Press Add a device, choose iPhone or iPad.
3. On the iPhone: Settings > Bluetooth, tap this PC's name, accept the pairing on both sides. Turn on Settings > Accessibility > Touch > AssistiveTouch, or the iPhone shows no pointer.
4. The iPhone appears in the app. Press Control now, or push the pointer through its coloured line. Move, click, type.
5. Push back the other way, or press the left Ctrl key three times, to return to the PC.

SEE ITS SCREEN (optional): add a computer as a device, choose it on the Arrange page and press See its screen. Open the address shown there in that computer's browser, on the same network. The browser warns once, because the page comes from this PC with its own certificate: choose Advanced > Proceed. Press Share this screen and agree. The picture appears in the window on this PC. Closing the window ends it. On an iPhone or iPad this is not offered, and the app says so.

WITHOUT SUITABLE BLUETOOTH (for example in a virtual machine): the app opens and, after Get started, says what is missing and what is needed. This is expected.

The app stays in the notification area when its window is closed. To exit: right-click the icon > Quit.

INPUT HOOKS are used only to pass input to the paired device. They start after Get started. The CLIPBOARD is read only when the user presses Ctrl+Alt+V while on the other device. Nothing is recorded or sent anywhere else. Source code: https://github.com/mahendra-shah/oneCursor
```

Then **Submit to the Store**. Microsoft's check takes up to three working days.

## Later versions

Raise the number and upload the new file: `build-store.ps1 -Version 1.0.1`. The names are remembered. The last digit in the package stays 0; the Store uses it.
