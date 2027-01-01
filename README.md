<div align="center">

<img src="docs/hero.svg" width="100%" alt="PodBridge: your PC's sound, on your HomePod">

**Stream everything you hear on a Windows PC to a HomePod or HomePod mini over AirPlay 2.**

[**Download PodBridge-Setup.exe**](https://github.com/Brian95852/PodBridge/releases/latest/download/PodBridge-Setup.exe) &nbsp;·&nbsp; [Installation](#installation) &nbsp;·&nbsp; [What's new](https://github.com/Brian95852/PodBridge/releases/latest) &nbsp;·&nbsp; [Video sync extension](#browser-extension-video-sync)

[![Latest release](https://img.shields.io/github/v/release/Brian95852/PodBridge)](https://github.com/Brian95852/PodBridge/releases/latest)
![Platform](https://img.shields.io/badge/platform-Windows%2010%20%7C%2011-0078D4)
[![License: MIT](https://img.shields.io/badge/license-MIT-green)](LICENSE)

<sub>Windows 10 & 11 (x64) · HomePod & HomePod mini · English, Turkish & Traditional Chinese · no runtime needed</sub>

</div>

<br>

<table>
  <tr>
    <td width="55%" valign="middle">
      PodBridge lives in the system tray. Pick your HomePod and whatever plays on the PC (music, games, calls,
      video) comes out of the speaker, lossless and encrypted like Apple's own senders.
      <br><br>
      The volume keys turn the HomePod up and down, the computer's speakers go quiet while you stream, and a
      browser extension delays video so lips and sound line up.
      <br><br>
      Small (about 2.5 MB), installs without administrator rights, and keeps itself up to date.
    </td>
    <td width="45%" align="center">
      <img src="docs/panel.png" alt="PodBridge panel" width="300">
    </td>
  </tr>
</table>

## Contents

- [Features](#features)
- [Requirements](#requirements)
- [Installation](#installation)
- [Using PodBridge](#using-podbridge)
- [Latency](#latency)
- [Browser extension: video sync](#browser-extension-video-sync)
- [How it works](#how-it-works)
- [Updates](#updates)
- [Troubleshooting](#troubleshooting)
- [Building from source](#building-from-source)
- [Command-line tools](#command-line-tools)
- [Known limitations](#known-limitations)
- [Privacy](#privacy)
- [License and credits](#license-and-credits)

## Features

<table>
  <tr>
    <td width="50%" valign="top">
      <h4>🔊 System-wide audio</h4>
      Whatever plays on the PC goes to the HomePod. Every HomePod is [a speaker in
      Windows](#homepods-as-windows-speakers): choose it like a Bluetooth speaker and PodBridge connects.
    </td>
    <td width="50%" valign="top">
      <h4>🎧 AirPlay 2, lossless</h4>
      Realtime ALAC, encrypted end to end like Apple's own senders. Pairing is transient: no PIN, nothing stored on
      the HomePod.
    </td>
  </tr>
  <tr>
    <td width="50%" valign="top">
      <h4>⌨️ Feels built in</h4>
      While streaming, the volume keys and taskbar slider control the HomePod, the mute key mutes it, a Windows 11
      style pop-up shows the level, and the computer's speakers stay quiet. Everything is restored when you
      disconnect.
    </td>
    <td width="50%" valign="top">
      <h4>🎬 Video in sync</h4>
      An extension for Chrome, Edge, Brave, Opera and Firefox delays web video by the audio latency, so lips and
      sound line up. Low, Balanced and Stable presets set the buffer.
    </td>
  </tr>
  <tr>
    <td width="50%" valign="top">
      <h4>🔁 Resilient</h4>
      Reconnects after network drops and sleep, follows changes of the default audio device, and steps aside
      politely when an iPhone takes over the HomePod. HomePods are found over mDNS automatically.
    </td>
    <td width="50%" valign="top">
      <h4>🪟 A proper Windows app</h4>
      Windows 11 style panel and menus in light or dark, <code>Ctrl+Alt+P</code> hotkey, optional start with
      Windows, automatic updates, and experimental stereo with two HomePods.
    </td>
  </tr>
</table>

## Requirements

- Windows 10 or 11, 64-bit
- HomePod or HomePod mini on the same local network
- In the Home app, **Home Settings > Speakers & TV > Allow Speaker & TV Access** must allow your computer, for example **Everyone on the Same Network**

## Installation

1. Download [`PodBridge-Setup.exe`](https://github.com/Brian95852/PodBridge/releases/latest/download/PodBridge-Setup.exe) from the latest release.
2. Run it. Windows SmartScreen may warn because it is not signed: choose **More info > Run anyway**.
3. Click **安裝** (Install), then **啟動** (Start); the setup window is in Traditional Chinese only. PodBridge goes to `%LOCALAPPDATA%\Programs\PodBridge`, for your user account only. Running a newer setup updates it.
4. On first launch PodBridge adds itself to startup and to the Start menu. Both can be undone from the panel or with **Uninstall…** in the tray menu, which removes PodBridge with its settings, firewall rule and audio driver.
5. Click **Allow** in the panel and accept the UAC prompt. This installs the audio driver that makes [HomePods speakers in Windows](#homepods-as-windows-speakers) and adds one inbound firewall rule: UDP only, for this program only, from the local subnet only. The HomePod needs the rule to send clock sync and retransmit requests.
6. Choose the HomePod as the output in the Windows sound settings or the taskbar's volume panel.

If **Smart App Control** is turned on, Windows blocks unsigned programs that have no reputation, and PodBridge will not start.

## Using PodBridge

Click the tray icon to open the panel.

| Control | What it does |
|---|---|
| HomePod list | Shows which HomePod is playing. Click that one to disconnect, and again to reconnect. Clicking another one opens the Windows sound settings, where you [choose the HomePod](#homepods-as-windows-speakers). |
| HomePod pictures | Show the model and color. Every model is recognized, of the colors midnight (or space gray) and white; for another one, right-click the HomePod and pick it. |
| Volume | HomePod volume; follows changes made on the HomePod itself. The Windows volume keys do the same while streaming. |
| Latency: Low / Balanced / Stable | Buffer size of the stream. Takes effect immediately; an active stream reconnects for a moment. |
| Latency: Edit | Change the buffer length of each preset (50 to 2000 ms). |
| Volume keys control the HomePod | While streaming, the volume and mute keys and the taskbar volume slider control the HomePod. Turn off to keep them on the computer. |
| Start with Windows | Adds or removes PodBridge from startup. |

The tray icon shows the HomePod in use, with a blue dot while streaming and an orange dot when something needs attention.
`Ctrl+Alt+P` disconnects from the HomePod and connects to it again.

While streaming, the volume up and down keys change the HomePod volume in 2% steps (hold to repeat), the mute key mutes and unmutes the HomePod, and the taskbar volume slider follows the HomePod. PodBridge takes the keys for itself during streaming, so Windows never unmutes the computer's speakers; instead of the Windows volume pop-up, PodBridge shows its own in the same place, with the HomePod level. When streaming stops, or with **Volume keys control the HomePod** turned off, the keys work on the computer as usual.

Right-click the tray icon for **Open log folder**, **Language**, **Check for updates**, **Update automatically**, **Prioritize audio on the network**, **Uninstall…** and **Exit**.

### HomePods as Windows speakers

Every HomePod PodBridge has found gets its own entry in the Windows sound output list, under its own name, next to your speakers and Bluetooth headphones. PodBridge connects only when you choose a HomePod there; choosing another output disconnects.

Windows only lists speakers that have a driver, so PodBridge asks once for permission to install one. It is the kernel driver of [Synchronous Audio Router](https://github.com/eiz/SynchronousAudioRouter), signed by Microsoft and included in PodBridge unchanged; nothing else of that program is installed. It needs Windows 10 version 2004 or later. Uninstalling PodBridge also removes the driver.

- The entries exist while PodBridge runs.
- The names come from the HomePods. After you rename one in the Home app, Windows gets a new entry with the new name; choose it again there.
- At startup PodBridge connects if a HomePod is the Windows output.
- After you disconnect in the panel, click the HomePod there again, or choose another output in Windows and then the HomePod, to reconnect.
- Apps that are sent to a HomePod one by one in the Windows volume mixer are only heard if that HomePod is also the default output.

### Stereo with two HomePods (experimental)

There are two ways to play in stereo on two HomePods:

- **A pair made in the Home app** shows up in the list as one entry, "Name (stereo pair)". PodBridge sends the full stereo signal to both HomePods; whether they split it into left and right is up to the HomePods. Reports from other AirPlay senders say original HomePods do and HomePod minis may play full stereo on both.
- **A pair made in PodBridge** works with any two HomePods that are not paired in the Home app. In the panel, click the small **Stereo…** link at the top right, pick a **Left speaker** and a **Right speaker**, and a "Left + Right (stereo)" entry appears in the panel. PodBridge sends the left channel to one and the right channel to the other.

Both HomePods get one session each on a single timeline: the audio is read from the capture once, every packet carries the same timestamp on both, and both sync to the same clock. Volume and the volume keys apply to both. If one HomePod drops out, both are restarted together. Both kinds are untested with real hardware so far; how closely two HomePods stay in step in this mode is not measured.

**Prioritize audio on the network** (on by default) tags the stream's packets for the priority queues and pauses Wi-Fi background scans while streaming. If you hear crackles or short cuts, try turning it off: some routers handle tagged packets worse than plain ones. Changing it restarts an active stream.
The interface language is English, Türkçe or 繁體中文; the default follows the Windows display language.

## Latency

AirPlay buffers audio on the speaker, so sound always arrives a little late. PodBridge lets you trade buffer size for robustness.

End-to-end latency was measured with a microphone: a click played on the Windows output, timed until it came out of a HomePod mini on Wi-Fi.

| Preset | Buffer (default) | End-to-end latency | Notes |
|---|---|---|---|
| Low | 120 ms | about 420 ms | Measured. Clean on the test network. |
| Balanced | 200 ms | about 570 ms | Measured. |
| Stable | 1000 ms | about 1.4 s | Estimated from the trend, not measured. |

- At 50 ms the latency was about 270 ms but crackling was heard. The HomePod asks for packets 70 ms ahead and Wi-Fi jitter adds to that, so buffers below about 100 ms are risky.
- Your numbers depend on the network. Wired Ethernet on the PC side usually helps.
- PodBridge's own capture buffer is about 30 ms; most of the latency is the HomePod's buffer and processing.

## Browser extension: video sync

Because AirPlay audio arrives late, video in the browser runs ahead of the sound. Apple devices hide this by delaying the picture. The extension does the same: while PodBridge streams to a HomePod, it shows each video frame as late as the audio, then turns itself off when streaming stops.

The extension follows the browser language (English, Turkish or Traditional Chinese).

### Install

The extension is in the `BrowserExtension` folder (also attached to the release as a zip).

**Chrome, Edge, Brave, Opera**

1. Open the extensions page: `chrome://extensions`, `edge://extensions`, `brave://extensions` or `opera://extensions`.
2. Turn on **Developer mode**.
3. Click **Load unpacked** and select the `BrowserExtension` folder.
4. Pin the extension from the puzzle icon so its button stays visible.

**Firefox 132 or newer**

1. Open `about:debugging#/runtime/this-firefox`.
2. Click **Load Temporary Add-on…** and select `manifest.json` in the `BrowserExtension` folder.
3. Click the extension button and choose **Allow access to local PodBridge**.

A temporary add-on is removed when Firefox closes. Permanent installation needs signing by Mozilla.

Safari is not supported.

### Use

Open the extension popup to see the status, turn sync on or off, and fine-tune the delay by ±300 ms if the picture is still slightly ahead of or behind the sound.

### How the extension gets the delay

PodBridge serves its state at `http://127.0.0.1:47389/status`:

```json
{ "app": "PodBridge", "streaming": true, "latencyMs": 420, "device": "Living Room" }
```

- Bound to `127.0.0.1`, so it is reachable only from this computer.
- No CORS headers, so web pages cannot read it; only the extension can.
- Requests with a foreign `Host` header are rejected, which blocks DNS rebinding.
- `latencyMs` is the end-to-end estimate for the active preset, interpolated from the measurements above.

### Extension limitations

- Netflix, Disney+ and other DRM-protected video cannot be copied by the browser, so it plays normally without delay.
- Captions and player controls are not delayed.
- If a site makes the `<video>` element itself fullscreen (most sites fullscreen the player container instead), the delay stops while fullscreen.

## How it works

```
Windows audio ──► WASAPI loopback ──► resampler ──► ring buffer ──► AirPlay 2 sender ──► HomePod
 (default output)   (+ silent stream     (sinc, drift      (30 ms)       (ALAC, ChaCha20,
                     to keep it alive)    compensation)                    RTP over UDP)
```

**Audio capture** (`rust/src/audio/loopback.rs`). WASAPI loopback on the default render device. A silent render stream keeps the capture running when nothing plays. Any channel layout is downmixed to stereo, resampled to 44.1 kHz with a 32-tap Kaiser-windowed polyphase sinc filter and dithered to 16 bits. The sample rate is trimmed by up to ±0.3% to absorb drift between the sound card clock and the network timeline.

**AirPlay 2 session** (`rust/src/protocol/session.rs`):

1. HAP transient pair-setup (SRP-6a with the fixed PIN 3939, 3072-bit group, SHA-512).
2. The RTSP control channel switches to ChaCha20-Poly1305 framing; keys come from HKDF-SHA512 over the SRP session key.
3. `GET /info`, session `SETUP` (binary plist, NTP timing), event channel, `RECORD`, stream `SETUP` (realtime type 96, ALAC).
4. Audio: 352-frame uncompressed ALAC packets, encrypted with the first 32 bytes of the pairing secret, sent over RTP/UDP and paced from a high-resolution timer on an MMCSS "Pro Audio" thread.
5. Sync packets every second, an NTP timing responder, a retransmit backlog, `POST /feedback` keep-alives and answers on the encrypted event channel keep the session healthy.

**Speakers and volume** (`rust/src/audio/local_output.rs`). The local endpoint is muted and its volume slider is mapped to the HomePod volume. Loopback capture is unaffected by the endpoint mute or volume (verified with `--probe-volume`). The previous state is saved to disk and restored even after a crash, or when an unplugged output returns.

**Discovery** (`rust/src/protocol/mdns.rs`). One-shot mDNS queries for `_airplay._tcp` from a random port on every active interface; only HomePods (`AudioAccessory*` models) are listed.

**Reconnection** (`rust/src/engine.rs`). Backoff of 1, 2, 4, 8, 15 and 30 seconds, with a fresh mDNS lookup each time in case the address changed. If the HomePod closes the session after it has been running, PodBridge assumes another device took over and does not fight back.

**Video sync** (`BrowserExtension/delay-core.js`). An opaque canvas is placed over each video. On every animation frame the current video frame is copied with `createImageBitmap`, queued with a due time of now plus the delay, and drawn on the canvas when due. The video stays visible underneath because browsers stop presenting frames of a transparent video.

### Project layout

| Path | Contents |
|---|---|
| `rust/src/main.rs` | Entry point, single-instance handling, command-line tools |
| `rust/src/engine.rs` | Session lifecycle, reconnects, volume |
| `rust/src/settings.rs` | Settings, latency presets and estimates |
| `rust/src/status.rs` | Local status endpoint for the extension |
| `rust/src/firewall.rs` | Firewall rule through an elevated copy of the app |
| `rust/src/driver.rs`, `rust/driver/` | Installs the audio driver; the driver itself |
| `rust/src/updater.rs` | Updates from GitHub releases |
| `rust/src/protocol/` | AirPlay session, SRP, TLV8, binary plist, ALAC, encrypted framing, mDNS, a mock HomePod for the tests |
| `rust/src/audio/` | Loopback capture, resampler, local speaker control, HomePods as Windows speakers |
| `rust/src/ui/` | Tray icon, panel, preset editor, volume pop-up |
| `rust/src/tools/` | Measurement tools |
| `rust/setup/`, `installer/` | Setup program and the MSI inside it |
| `BrowserExtension/` | Video sync extension (Manifest V3) |
| `tools/delay-test.html` | Measures the extension's delay core in a browser |
| `tools/make-icons.py` | Draws the icons |

## Updates

PodBridge updates itself:

1. Once a day (first check a minute after start) PodBridge asks GitHub for the latest release.
2. If it is newer, `PodBridge.exe` is downloaded to `%LOCALAPPDATA%\PodBridge\update` and checked against the SHA-256 digest GitHub lists for the file. A download that does not match is deleted.
3. The update is installed only when nothing is streaming and the panel is closed: right away, 30 seconds after streaming stops, or at the next start of PodBridge. PodBridge restarts and shows a notification.

The new version replaces the exe in the same folder, so the firewall rule and startup entry keep working. If the folder is not writable (for example under Program Files), PodBridge says so and you can run the setup by hand.

Use **Check for updates** in the tray menu to check now, and **Update automatically** to turn it off. The browser extension does not update itself; reload it from the release zip when its version changes.

## Troubleshooting

**"Permission needed".** The HomePod's timing packets cannot reach the PC, or the audio driver is missing. Click **Allow** in the panel and accept the UAC prompt. The network profile does not matter; the firewall rule covers all profiles but only the local subnet.

**"The HomePod refused pairing".** Check **Allow Speaker & TV Access** in the Home app (see Requirements).

**No HomePod found.** The PC and HomePod must be on the same network and subnet. Some routers block mDNS between Wi-Fi and Ethernet, or between bands.

**Crackling or dropouts.** Switch to Balanced or Stable, or raise the Low buffer with **Edit**, and try turning off **Prioritize audio on the network** in the tray menu. Every 30 seconds the log records underruns, retransmits and capture skips (buffered audio dropped on the computer), and every retransmit request is logged with how long ago the requested packets were sent; a request older than the buffer cannot be played in time.

**A HomePod is missing in the Windows sound settings.** Open the panel. If it asks for permission, click **Allow**. The entries exist only while PodBridge runs.

**Logs.** `%LOCALAPPDATA%\PodBridge\log.txt`, or **Open log folder** in the tray menu.

## Building from source

Needs [Rust](https://rustup.rs) with the MSVC toolchain and the Visual Studio C++ Build Tools. Run these from the `rust` folder:

```
cargo build --release
cargo test
```

The result is `target\release\PodBridge.exe`, a single file without further requirements.

`build.ps1` in the main folder builds the app, packs it into an MSI and puts that into the setup program:
`dist\PodBridge-Setup-<version>.exe`. It needs PowerShell 7 and WiX 5 (`dotnet tool install -g wix --version 5.0.2`).
The version is in `rust\Cargo.toml` and `rust\setup\Cargo.toml`. `release.ps1` runs the tests, builds
everything on this computer and uploads it as a GitHub release.

One more test only runs when asked for. It streams from a real output device and changes its volume:

```
set PODBRIDGE_TEST_DEVICE=part of the name of an output device nobody is listening to
cargo test real_audio -- --ignored
```

The app, installer and extension icons are drawn by a script (needs Python with numpy and Pillow):

```
python tools/make-icons.py
```

## Command-line tools

| Command | Purpose |
|---|---|
| `PodBridge --test --ip <ip> --seconds 30 --latency 5292 [--loopback] [--tone 440] [--volume 25]` | Stream a tone or the PC audio to a HomePod without the UI |
| `PodBridge --measure --ip <ip> --latency 5292 --volume 25` | Measure end-to-end latency with the microphone (data stays in memory) |
| `PodBridge --sweep --ip <ip> --values 200,150,120,100 --seconds 15` | Play the PC audio with a series of buffers to find the smallest clean one by ear |
| `PodBridge --probe-volume` | Check that loopback capture is independent of the endpoint volume |
| `PodBridge --probe-keys` | Press the volume and mute keys in software and check that they reach PodBridge without unmuting the speakers; volume and mute are restored |
| `PodBridge --audio-status` | List output devices and the apps playing on them |
| `PodBridge --render-ui <png> [--language tr\|zh-TW]` | Render the panel to an image |
| `PodBridge --render-osd <png> [--percent 42] [--muted] [--light] [--scale 1.5]` | Render the volume pop-up to an image |
| `PodBridge --render-tray <png> [--streaming] [--model AudioAccessory6,1] [--color 1] [--light] [--scale 1.5]` | Render the tray icon to an image |

`--latency` is in frames at 44.1 kHz (5292 frames = 120 ms).

## Known limitations

- PodBridge captures whatever goes to the default output, so sending only one app to the HomePod is not possible.
- Only HomePods are listed. Apple TV and Mac receivers need PIN pairing, which is not implemented.
- Stereo with two HomePods is experimental and has not been tried on real hardware. Multi-room playback (the same audio on several HomePods in different rooms) is not offered.
- Games and other apps without A/V sync still feel the latency.
- The executable is not code-signed.

## Privacy

This program will not transfer any information to other networked systems unless specifically requested by the user or the person installing or operating it.

In practice: audio goes only to the HomePod you pick, on your local network. The browser extension talks only to PodBridge on the same computer (`127.0.0.1`). There is no telemetry and no account.

The only request to the internet is the update check: once a day PodBridge asks the public GitHub API for the latest release of this repository (`api.github.com/repos/Brian95852/PodBridge/releases/latest`) and, when there is a newer version, downloads `PodBridge.exe` from GitHub. The request carries nothing but PodBridge's version in the `User-Agent` header; GitHub sees your IP address as with any web request ([GitHub's privacy statement](https://docs.github.com/site-policy/privacy-policies/github-general-privacy-statement)). Turn off **Update automatically** in the tray menu to stop it. Settings and the log stay in `%LOCALAPPDATA%\PodBridge`.

## License and credits

PodBridge is released under the [MIT License](LICENSE).

PodBridge was created by [Heymez0](https://github.com/Heymez0/PodBridge). This repository is a rewrite of it in Rust, with Traditional Chinese, a setup program and new icons.

The AirPlay 2 sender was written from scratch, using [airplay2-sender-cpp](https://github.com/akustikrausch/airplay2-sender-cpp) (Apache-2.0) and [pyatv](https://github.com/postlund/pyatv) (MIT) as protocol references; no code was copied. See [NOTICE.txt](NOTICE.txt).

PodBridge is an independent project and is not affiliated with, authorized or endorsed by Apple Inc. AirPlay and HomePod are trademarks of Apple Inc., used only to describe compatibility. PodBridge contains no Apple code, keys or certificates.
