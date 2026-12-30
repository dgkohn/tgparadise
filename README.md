<div align="center">

# Tamagotchi Paradise Emulator for Wear OS

<img width="480" height="480" alt="image" src="https://github.com/user-attachments/assets/6f94eb61-9a0a-41c3-949e-4474bffdb458" />

**The Capybara emulator core on your wrist.**

[Capybara project website](https://infinition.github.io/capybara/) |
[Original project](https://github.com/infinition/capybara) |
[License: GPL-3.0](LICENSE)

</div>

This experimental Android port runs the [Capybara](https://infinition.github.io/capybara/)
emulator core on a Wear OS watch. Capybara is a Rust emulator for the Sonix
SNC73410; this port adds a native JNI bridge and a watch-sized interface for
Tamagotchi Paradise. Refer to the original project for the emulator, its
capabilities, and desktop releases.

## What you need

- A Wear OS watch or emulator running Android 11 (API 30) or newer.
- Your own Tamagotchi Paradise firmware dump and its matching device key.
- Android Studio, Android SDK Platform 37, and an Android NDK.
- Rust and the Android target for your device: `aarch64-linux-android` for
  arm64 watches, or `x86_64-linux-android` for an x86-64 emulator.

No firmware or device keys are supplied by this project. Use a dump from a
console you own. **The firmware and key are packaged into the APK: keep both
the files and your APK private.** Do not commit or distribute them.

## Bring your firmware and key

1. Obtain a flash dump from your own console and import it into desktop
   Capybara. Once you have the matching key, confirm the dump boots there.
2. Locate the imported dump in the `firmwares` subfolder of Capybara's data
   folder:

   | Desktop OS | Data folder |
   | --- | --- |
   | Windows | `%APPDATA%\Capybara\data` |
   | macOS | `~/Library/Application Support/Capybara` |
   | Linux | `~/.local/share/capybara` |

   A custom desktop machine profile uses its own data folder instead. If
   Capybara could not copy the dump, use your original dump file.
3. Find the matching key file next to the dump. For example, the sidecar for
   `my-dump.bin` is `my-dump.bin.key`. If it is not there, Capybara may have a
   `cle-device.txt` in the data folder; only use it if it is the matching key
   for your dump. The key is a plain-text hexadecimal value, not the firmware
   file itself.
4. Copy the dump and its matching key into `wear/app/src/main/assets/` and
   name the copies exactly:

   ```text
   wear/app/src/main/assets/Tamagotchi_Planets.bin
   wear/app/src/main/assets/Tamagotchi_Planets.key
   ```

   The names are currently hard-coded; they do not have to match the edition
   of your original dump. The key file must contain only the hexadecimal key
   (an optional `0x` prefix and surrounding whitespace are accepted).
5. Rebuild and reinstall the APK whenever you change either asset. The app
   reads them at startup; it does not offer a firmware picker.

## Build and install

Open `wear/` in Android Studio and configure the SDK and NDK. The Gradle
wrapper downloads its required Gradle version. Build the JNI library from the
repository root in **release** mode, then put it under the ABI directory that
matches your device. Gradle does not build the Rust library automatically.

For example, in Windows PowerShell, set `ANDROID_NDK_HOME` to your installed
NDK directory and run from the repository root:

```powershell
rustup target add aarch64-linux-android x86_64-linux-android

$bin = Join-Path $env:ANDROID_NDK_HOME 'toolchains\llvm\prebuilt\windows-x86_64\bin'
$env:CARGO_TARGET_AARCH64_LINUX_ANDROID_LINKER = Join-Path $bin 'aarch64-linux-android21-clang.cmd'
$env:CARGO_TARGET_X86_64_LINUX_ANDROID_LINKER = Join-Path $bin 'x86_64-linux-android21-clang.cmd'

cargo build -p android-jni --release --target aarch64-linux-android
cargo build -p android-jni --release --target x86_64-linux-android

New-Item -ItemType Directory -Force wear\app\src\main\jniLibs\arm64-v8a, wear\app\src\main\jniLibs\x86_64 | Out-Null
Copy-Item target\aarch64-linux-android\release\libandroid_jni.so wear\app\src\main\jniLibs\arm64-v8a\
Copy-Item target\x86_64-linux-android\release\libandroid_jni.so wear\app\src\main\jniLibs\x86_64\
```

You only need to build and copy the ABI you intend to run. On other host
systems, use the matching NDK host toolchain and Android clang linker.

From `wear/`, build the debug APK:

```powershell
.\gradlew.bat :app:assembleDebug
```

On macOS or Linux, use `./gradlew :app:assembleDebug` instead. The APK is
written to `wear/app/build/outputs/apk/debug/app-debug.apk`. Install it using
Android Studio or ADB after connecting your watch or starting a compatible
emulator:

```text
adb install -r app/build/outputs/apk/debug/app-debug.apk
```

The install command above assumes your working directory is `wear/`.

## Controls and saves

- Tap or hold the **A**, **B**, and **C** buttons on the watch face.
- Drag vertically on the LCD, or use the watch crown/bezel, to turn the dial.
- Long-press the LCD to press the dial.
- The app saves when it is paused. Saves are stored in the app's private
  storage; uninstalling the app may remove them.

The emulation loop runs in the background, but performance depends on the
device. On a slower watch, gameplay may run below real time. The port advances
the emulated RTC when it drops excess CPU catch-up time; timing and behavior
can still differ from the physical device.

## Project layout

- `wear/` — Wear OS app and display/input handling.
- `android-jni/` — Rust JNI bridge.
- `src/emulator/` — shared Capybara emulator core.

## License and attribution

The emulator core is the work of the
[Capybara project](https://infinition.github.io/capybara/). This repository is
licensed under [GPL-3.0](LICENSE). Tamagotchi and related names belong to their
respective owners.
