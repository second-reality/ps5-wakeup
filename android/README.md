# ps5-wakeup for Android

## Build

It needs a JDK (17 or later), Rust installed with `rustup`, and the
[Android SDK](https://developer.android.com/studio), with its NDK.

On Debian (13 or later), install the packages:

```sh
sudo apt install default-jdk-headless gcc libc6-dev rustup sdkmanager
rustup default stable
```

Set `ANDROID_HOME` to the folder of the SDK, which is where `sdkmanager`
installs it and where the build finds it. Add this line to your `~/.bashrc` to
make it permanent:

```sh
export ANDROID_HOME="$HOME/Android/Sdk"
```

Accept the licenses of the SDK, and install the NDK. The build downloads the
other parts of the SDK:

```sh
mkdir -p "$ANDROID_HOME"
sdkmanager --licenses
sdkmanager "ndk;29.0.14206865"
```

Then, on any system, from this folder:

```sh
rustup target add aarch64-linux-android
./gradlew assembleRelease
```

The application is `app/build/outputs/apk/release/app-release.apk`.
