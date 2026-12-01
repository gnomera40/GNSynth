set "GRADLE_USER_HOME=%CD%\src-tauri\gen\android\.gradle\verification-home"
set "ANDROID_USER_HOME=%CD%\src-tauri\gen\android\.gradle\android-user"
set "CARGO_HOME=%CD%\src-tauri\gen\android\.gradle\build-cargo-home"
set "CARGO_NET_OFFLINE=true"
npm.cmd run tauri -- android build --debug --apk --target aarch64