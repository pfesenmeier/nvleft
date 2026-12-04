#!/usr/bin/env bash
# Builds nvright.app on macOS. With --install, copies it to ~/Applications.
set -euo pipefail
cd "$(dirname "$0")/.."

install=false
for arg in "$@"; do
    [[ $arg == --install ]] && install=true
done

cargo build --release >&2

version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
app=target/release/nvright.app
rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp target/release/nvright "$app/Contents/MacOS/nvright"

# Icon: every size iconutil wants, scaled from the 256 px PNG.
iconset=$(mktemp -d)/nvright.iconset
mkdir -p "$iconset"
for size in 16 32 128 256; do
    sips -z $size $size assets/icon-256.png --out "$iconset/icon_${size}x${size}.png" >/dev/null
    double=$((size * 2))
    [[ $double -le 256 ]] &&
        sips -z $double $double assets/icon-256.png --out "$iconset/icon_${size}x${size}@2x.png" >/dev/null
done
iconutil -c icns "$iconset" -o "$app/Contents/Resources/nvright.icns"

cat > "$app/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleName</key><string>nvright</string>
    <key>CFBundleDisplayName</key><string>nvright</string>
    <key>CFBundleIdentifier</key><string>io.github.nvright</string>
    <key>CFBundleExecutable</key><string>nvright</string>
    <key>CFBundleIconFile</key><string>nvright</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleVersion</key><string>$version</string>
    <key>CFBundleShortVersionString</key><string>$version</string>
    <key>LSMinimumSystemVersion</key><string>11.0</string>
    <key>NSHighResolutionCapable</key><true/>
    <key>NSSupportsAutomaticGraphicsSwitching</key><true/>
</dict>
</plist>
EOF

# Ad-hoc signature, required to run on Apple silicon.
codesign --force --deep --sign - "$app"

if $install; then
    mkdir -p ~/Applications
    rm -rf ~/Applications/nvright.app
    cp -R "$app" ~/Applications/
    echo "installed ~/Applications/nvright.app" >&2
else
    echo "built $app" >&2
fi
