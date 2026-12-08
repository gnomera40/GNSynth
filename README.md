# GNSynth

GNSynth is a SoundFont-based MIDI player and live mixer for Windows and Android. It uses FluidSynth for software synthesis and has a React interface backed by Rust and Tauri.

## Features

- Browse and play `.mid` and `.midi` files from folders or ZIP archives.
- Build playlists and save song mixer settings, SoundFonts, and playlists in profiles.
- Mix MIDI channels with mute, solo, per-channel SoundFont and preset selection, and a separate monitor mix.
- Play through the internal FluidSynth engine or route MIDI to external devices, including over Wi-Fi.
- Control playback from a browser on the same local network with LAN Web Control.
- Android checks GitHub for stable updates on startup and periodically while the app is open. It downloads the APK, reuses a verified cached copy when available, and opens Android’s installation prompt. Use Preferences → General to check again or reopen the installer.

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

Android offers the stock GNSynth MIDI library as a separate download. If you skip it at startup, open **Preferences → MIDI Library → Download Starter Library**. You can also import your own MIDI folder or ZIP archive.

For a production APK with startup diagnostics, set `GNSYNTH_POSTHOG_PROJECT_TOKEN` to the PostHog project token in the build environment. Set `GNSYNTH_POSTHOG_REGION` to `EU` if the project uses EU hosting. The default is `US`.

```powershell
npm.cmd run tauri -- android build --apk --target aarch64
```

Configured release builds send a startup compatibility report automatically. Users can turn off **Share startup diagnostics** in **Preferences → General**.

Publish production Android builds as version tags such as `v1.0.0`. Attach the signed ARM64 build as `GNSynth-android-arm64.apk` so the in-app check can identify Android releases. Sign every public APK with the same release key so existing installs can update in place.

## Third-party notices

See [LICENSE-NOTICE.md](LICENSE-NOTICE.md) for FluidSynth and other third-party notices. The [public/licenses](public/licenses/) directory contains the jsQR and Lucide license texts.
