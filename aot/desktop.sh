#!/bin/sh
set -eu
cd "$(dirname "$0")/.."
export LIBRARY_PATH="$(sdl2-config --prefix)/lib${LIBRARY_PATH:+:$LIBRARY_PATH}"
sh aot/cargo.sh build --locked --release --features desktop --bin saturn
mkdir -p dist
cp aot/target/release/saturn dist/saturn
if [ "$(uname -s)" = Darwin ]; then
    app="dist/Saturn AOT.app"
    bin="$app/Contents/MacOS"
    lib="$app/Contents/Frameworks"
    res="$app/Contents/Resources"
    mkdir -p "$bin" "$lib" "$res"
    cp dist/saturn "$bin/saturn"
    python3 aot/package.py desktop > "$res/THIRD-PARTY.txt"
    sdl=$(otool -L dist/saturn | awk '/\/libSDL2.*dylib / {print $1; exit}')
    install -m 755 "$sdl" "$lib/libSDL2.dylib"
    install_name_tool -change "$sdl" @executable_path/../Frameworks/libSDL2.dylib "$bin/saturn"
    if strings "$sdl" | grep -q '@loader_path/libSDL3.dylib'; then
        prefix=$(brew --prefix sdl3)
        install -m 755 "$prefix/lib/libSDL3.dylib" "$lib/libSDL3.dylib"
        install -m 644 "$prefix/LICENSE.txt" "$res/SDL3-LICENSE.txt"
        install -m 644 "$(sdl2-config --prefix)/LICENSE.txt" "$res/SDL2-compat-LICENSE.txt"
    fi
    cat > "$app/Contents/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>io.github.takahirox.recompiler</string>
<key>CFBundleName</key><string>Saturn AOT</string>
<key>CFBundleExecutable</key><string>saturn</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>CFBundleShortVersionString</key><string>0.13.0</string>
<key>CFBundleVersion</key><string>2</string>
<key>NSHighResolutionCapable</key><true/>
</dict></plist>
PLIST
    codesign --force --sign - "$app"
    codesign --verify --deep --strict "$app"
    echo "$app"
fi
