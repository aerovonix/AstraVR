# AstraVR

An Android device as the "PC" for a standalone VR headset. AstraVR runs an ALVR
streaming server on a phone or tablet. The headset runs the stock **ALVR client** and
connects to it as it would to SteamVR on a desktop. Inside, you get a launcher, an
environment, and your Android apps as windows around you.

```
 Android device (arm64)                                   Headset
 ┌───────────────────────────────────────────┐   Wi-Fi   ┌───────────────────┐
 │ AstraVR host (Rust NativeActivity)        │◄──────────│ ALVR client       │
 │  ALVR server core (patched v20.14.1)      │ tracking, │ v20.14.1          │
 │  GLES 3.2: environment, launcher, windows │ buttons   │                   │
 │        │ (zero-copy input surface)        │──────────►│ decodes + shows   │
 │  MediaCodec H.264 / HEVC / AV1 encoder    │ video,    │                   │
 │  Audio mixer (theme, UI sounds, app audio)│ audio     │                   │
 └───────────────────────────────────────────┘           └───────────────────┘
```

Developed on a Snapdragon 8 Elite tablet (Android 16) streaming to a Quest 1 and a Quest 2. Other
devices and headsets should work but are untested; reports are welcome.

## What it does

- **Streaming**: the headset's resolution and refresh rates come from its handshake. You
  choose a percentage of its resolution, one of its refresh rates, the codec, bitrate,
  UDP or TCP, and the stream port. The ranges come from this device's hardware encoder
  (its top bitrate, and the largest frame it can encode at the chosen refresh rate), and a
  codec is offered only when the device can encode it and the headset can decode it.
- **Headsets**: discovered headsets ask to connect, and you allow or forget them. You can
  also add one by IP address. "Allow new headsets automatically" is off by default.
- **Android apps in VR**: each app opens on its own virtual display, shown as a window you
  can move, resize (if its manifest allows) and curve around you. Windows open at the size
  and orientation the app asks for, their audio plays in the headset instead of on the
  device's speakers, and a dock under the launcher minimizes, focuses and closes them.
- **Keyboard**: a floating keyboard you can move and resize, with autocorrect and voice
  typing through the headset's microphone (Android 13 or newer, using the device's own
  speech recognizer).
- **OpenXR apps**: AstraVR is the device's OpenXR runtime, so apps built with the Khronos
  loader find it by themselves and render to the headset (OpenGL ES; projection and quad
  layers, Android Surface panels, Touch controllers, haptics). Double-press the left menu
  button to open AstraVR over a running app; a single press goes to the app. The Harbor and
  its music unload while an app is running.
- **SteamVR, through [DroidDeck](https://github.com/Droid-Deck/DroidDeck)** (experimental):
  start Steam in DroidDeck, then open SteamVR from AstraVR's Library.
- **On the device's own screen**: a spectator view of what the headset sees, with no
  system bars, for recording. Tap it for a touch version of the launcher.
- **The Harbor**: a procedurally built night environment, with original music and sounds made
  in Vital (sources in `sounds-src/`): a slow, stretched ambient bed, and small glass blips that
  appear around you, stay put in the room as you turn, and ring out in a large reverb.

## Install and run

1. **Headset**: install the ALVR client **v20.14.1** (`alvr_client_android.apk` from the
   [ALVR v20.14.1 release](https://github.com/alvr-org/ALVR/releases/tag/v20.14.1)).
   The client and server versions must match.
2. **Android device** (Android 12 or newer, arm64): install `AstraVR.apk` from the
   [latest release](https://github.com/aerovonix/AstraVR/releases/latest), then open
   **AstraVR**.
3. **Window helper** (for Android apps in VR, and for SteamVR). It runs as the adb shell user, which is what
   lets it create trusted virtual displays, inject input and capture app audio.
   - **With [Shizuku](https://shizuku.rikka.app)** (no computer): start Shizuku (wireless
     debugging works) and allow AstraVR when it asks. AstraVR then starts the helper itself
     whenever it isn't running, including after an update.
   - **From a computer**, with the device on adb:
     ```powershell
     powershell -File tools\wm-helper.ps1
     ```
     Run it again after updating AstraVR.

   Either way the helper keeps running until a reboot; the launcher's Apps page says
   what's missing if it isn't.
4. Put both on the same network (5 or 6 GHz Wi-Fi) and open ALVR on the headset. It shows
   up under **Headset** on the launcher; press **Allow**. If discovery doesn't reach it,
   use **Add by IP** with the address the ALVR client shows.
5. The first connection negotiates resolution, and ALVR then asks for a "restart": the
   headset drops to its lobby and reconnects a few seconds later. That is expected.

Logs: `adb logcat -s AstraVR`.

### Files in `/sdcard/Android/data/dev.astravr.host/files/`

| File | What |
|---|---|
| `stream.json`, `launcher.json` | Stream and launcher settings (written by the app) |
| `menu_music.ogg` | Optional: your own menu music (Ogg Vorbis), played instead of the built-in theme |
| `clients.txt` | Optional: `name ip` per line, imported into the headset list once (renamed after) |
| `settings.txt` | Optional: `session_settings.<path> = <json>` per line, any ALVR setting |
| `grip.txt` | Optional: `pitch_degrees up_metres forward_metres`, adjusts how SteamVR holds the controllers. Read again every second, so you can tune it while playing |

## Build

Windows, with Rust (target `aarch64-linux-android`), `cargo-ndk`, a JDK (11 or newer), the
Android SDK (build-tools 36.1.0, platform 35) and NDK 29. The SDK is found through
`ANDROID_HOME`, else `%LOCALAPPDATA%\Android\Sdk`; newer build-tools and NDK versions are
used if those exact ones are missing.

```powershell
git submodule update --init --recursive
```
```powershell
git -C third_party/ALVR apply ../../alvr-android.patch
```
```powershell
python -I tools\package.py
```

The APK lands in `out/AstraVR.apk`, signed with a local key that is created on the first
build (`tools/astravr.keystore`, not in the repo). `--with-x86_64` adds an x86_64 library
for the emulator.

### ALVR patches (`alvr-android.patch`)

- `server_core/Cargo.toml`: `reqwest` without default TLS (it pulled in OpenSSL, unused).
- `adb/src/commands.rs`: Android uses the Linux platform-tools constant.
- `server_core/src/lib.rs`, `connection.rs`: an API for a host with no desktop dashboard.
  It covers settings, manual and listed clients, the connected headset's capabilities,
  disconnect, game audio pushed as PCM, and the headset's microphone handed to the host.
- `client_core/src/storage.rs`: a test client can keep its identity in a file of its own.

## Testing without a headset

`tools/probe` is a headless fake headset built on ALVR's real client core. It sends
tracking and reports the stream start, frame rate, bitrate, and whether every frame
carries a pose it sent. It also saves the raw video.

```powershell
tools\probe\target\release\astra_probe.exe 20 out\probe.h264
```

On the Android emulator, list the probe as `probe 10.0.2.2` in `clients.txt` and switch the
stream to TCP, because the emulator's NAT drops ALVR's UDP.

`tools/mockhmd` is a mock headset with scripted head, hands and buttons, and
`tools/xrtest` is a small OpenXR app that exercises the runtime and logs `XRTEST PASS`.
Together with an APK built `--with-x86_64`, they test the OpenXR path in the emulator.

## Layout

| Path | What |
|---|---|
| `host/src/` | The app (Rust): `lib.rs` main loop, `encoder.rs` MediaCodec, `gfx.rs`/`scene.rs` rendering, `launcher.rs` UI, `windows.rs` app windows and keyboard, `typing.rs` autocorrect and voice typing, `xr.rs` OpenXR apps, `audio.rs` mixer, `session.rs` ALVR settings and headsets |
| `host/java/` | Java helpers: `Wm`/`wm/Helper` (virtual displays, input, app audio capture via the shell user), `Immersive` |
| `openxr/`, `xrproto/` | The OpenXR runtime loaded into apps, and the protocol it hands frames to AstraVR with |
| `runtime/`, `host/java/dev/astravr/guest/` | An unfinished container for running Quest APKs unmodified |
| `assets/` | The Harbor scene (glTF), menu theme, wind ambience, interface sounds |
| `sounds-src/` | Vital presets and the menu audio scripts: `menu/compose_menu.py` (the theme), `menu/make_ambient.py` (stretched bed and blips), `menu/preview_ambience.py` (renders a listening preview with the host's own blip engine) |
| `tools/` | `package.py` (build), `wm-helper.ps1`, `probe/` and `mockhmd/` (fake headsets), `xrtest/` (OpenXR test app) |
| `third_party/ALVR/` | ALVR v20.14.1 (submodule) + `alvr-android.patch` |

## Roadmap

- Wired streaming, with the headset plugged straight into the Android device
- Cardboard apps in VR
- Notifications and quick settings in VR
- Vulkan apps in the OpenXR runtime
- Running Quest VR apps in this environment without modifying them

## Contributing

`main` is stable and `dev` is where work lands; changes go through `feat/` and `fix/`
branches and pull requests into `dev`. See `CONTRIBUTING.md`.

## Credits

- [ALVR](https://github.com/alvr-org/ALVR) (MIT) provides the streaming protocol and server core.
- The [Shizuku](https://github.com/RikkaApps/Shizuku-API) client library (Apache-2.0) starts
  the window helper; `tools/package.py` fetches it from Maven Central and checks its hashes.
- The theme and interface sounds were played on [Vital](https://vital.audio) from the
  presets in `sounds-src/`.
- UI by [egui](https://github.com/emilk/egui).

## License

MIT (see `LICENSE`), covering the code, the Harbor scene, the menu theme, the interface
sounds and the Vital presets in this repository. ALVR, in `third_party/ALVR`, is MIT
licensed by its own authors.
