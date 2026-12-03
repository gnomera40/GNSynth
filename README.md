# GNSynth

GNSynth is a SoundFont-based MIDI player and live mixer for Windows and Android. It uses FluidSynth for software synthesis and has a React interface backed by Rust and Tauri.

## Features

- Browse and play `.mid` and `.midi` files from folders or ZIP archives.
- Build playlists and save song mixer settings, SoundFonts, and playlists in profiles.
- Mix MIDI channels with mute, solo, per-channel SoundFont and preset selection, and a separate monitor mix.
- Play through the internal FluidSynth engine or route MIDI to external devices, including over Wi-Fi.
- Control playback from a browser on the same local network with LAN Web Control.
- Android checks for stable updates on startup. Open Preferences → General to check again or download an available update.

## Develop on Windows

Install Node.js with npm, Rust with the MSVC toolchain, the Visual Studio C++ Build Tools, and the WebView2 Runtime. Then run these commands in PowerShell.

```powershell
npm.cmd ci
npm.cmd run tauri -- dev
```

Run `npm.cmd run build` to type-check and build the frontend. Run `npm.cmd run tauri -- build` to build the desktop app and its NSIS installer.

## Build for Android

Set up a JDK, Android SDK Platform 37, and the Android NDK for Tauri. The ARM64 build also needs Android ARM64 builds of FluidSynth and its native dependencies in `src-tauri/gen/android/app/src/main/jniLibs/arm64-v8a/`. These native Android libraries are supplied locally.

```powershell
rustup target add aarch64-linux-android
npm.cmd ci
npm.cmd run tauri -- android build --debug --apk --target aarch64
```

Official Android releases include the stock GNSynth MIDI library. To include it in a local build, place the archive at `src-tauri/gen/android/app/src/main/assets/midi/starter-library.zip` before building. Git ignores this archive. You can also import your own MIDI folder or ZIP archive in the app.

Publish production Android builds as version tags such as `v1.0.0`. Attach the signed ARM64 build as `GNSynth-android-arm64.apk` so the in-app check can identify Android releases. Sign every public APK with the same release key so existing installs can update in place.

## Third-party notices

See [LICENSE-NOTICE.md](LICENSE-NOTICE.md) for FluidSynth and other third-party notices. The [public/licenses](public/licenses/) directory contains the jsQR and Lucide license texts.
