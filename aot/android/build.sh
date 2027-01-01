#!/bin/sh
set -eu
cd "$(dirname "$0")/../.."
sdk=${ANDROID_HOME:-$HOME/Library/Android/sdk}
ndk=${ANDROID_NDK_HOME:-$sdk/ndk/26.1.10909125}
case "$(uname -s)" in
 Darwin) host=darwin-x86_64 ;;
 Linux) host=linux-x86_64 ;;
esac
bt="$sdk/build-tools/35.0.0"
platform="$sdk/platforms/android-35/android.jar"
src=aot/android
sh "$src/cargo.sh" --locked
mkdir -p build/android dist
dir=$(mktemp -d build/android/apk.XXXXXX)
mkdir -p "$dir/classes" "$dir/lib/arm64-v8a" "$dir/assets"
cp aot/target/aarch64-linux-android/release/liborbit_aot.so "$dir/lib/arm64-v8a/"
"$ndk/toolchains/llvm/prebuilt/$host/bin/aarch64-linux-android28-clang" -Wall -Werror -Oz -shared -fPIC -Wl,-z,max-page-size=16384 -Wl,--no-undefined "$src/bridge.c" -L"$dir/lib/arm64-v8a" -lorbit_aot -landroid -o "$dir/lib/arm64-v8a/liborbit_bridge.so"
python3 aot/package.py android > "$dir/assets/THIRD-PARTY.txt"
javac -encoding UTF-8 --release 11 -classpath "$platform" -d "$dir/classes" "$src"/*.java
"$bt/d8" --min-api 28 --lib "$platform" --output "$dir" "$dir"/classes/io/github/takahirox/recompiler/*.class
name=saturn-arm64
debug=
if [ "${TEST_APK:-0}" = 1 ]; then debug=--debug-mode;name=saturn-arm64-test;fi
"$bt/aapt2" link -I "$platform" --manifest "$src/AndroidManifest.xml" $debug -A "$dir/assets" -o "$dir/base.apk"
(cd "$dir" && zip -q base.apk classes.dex lib/arm64-v8a/*.so)
"$bt/zipalign" -f 4 "$dir/base.apk" "$dir/aligned.apk"
key=build/android/local.p12
if [ ! -f "$key" ]; then
    (umask 077; keytool -genkeypair -keystore "$key" -storepass android -alias local -keyalg RSA -keysize 3072 -validity 3650 -dname "CN=Local Development")
fi
"$bt/apksigner" sign --ks "$key" --ks-pass pass:android --out "dist/$name.apk" "$dir/aligned.apk"
"$bt/apksigner" verify "dist/$name.apk"
echo "dist/$name.apk"
