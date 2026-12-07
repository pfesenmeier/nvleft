#!/usr/bin/env bash
# Builds nvright.app on macOS. NVRIGHT_SIGN=<identity> signs it with a Developer ID. With --install, copies it to ~/Applications and
# puts an `nvright` command in ~/.local/bin (or $NVRIGHT_BIN).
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
    <key>CFBundleDocumentTypes</key>
    <array>
        <dict>
            <key>CFBundleTypeName</key><string>Text</string>
            <key>CFBundleTypeRole</key><string>Editor</string>
            <key>LSHandlerRank</key><string>Alternate</string>
            <key>LSItemContentTypes</key>
            <array>
                <string>public.text</string>
                <string>public.plain-text</string>
                <string>public.source-code</string>
                <string>public.script</string>
                <string>public.shell-script</string>
                <string>public.json</string>
                <string>public.xml</string>
                <string>public.yaml</string>
                <string>net.daringfireball.markdown</string>
                <string>public.data</string>
            </array>
        </dict>
        <dict>
            <key>CFBundleTypeName</key><string>Folder</string>
            <key>CFBundleTypeRole</key><string>Viewer</string>
            <key>LSHandlerRank</key><string>Alternate</string>
            <key>LSItemContentTypes</key>
            <array><string>public.folder</string></array>
        </dict>
    </array>
    <key>CFBundleURLTypes</key>
    <array>
        <dict>
            <key>CFBundleURLName</key><string>io.github.nvright.open</string>
            <key>CFBundleURLSchemes</key><array><string>nvright</string></array>
        </dict>
    </array>
</dict>
</plist>
EOF

# With NVRIGHT_SIGN set to a Developer ID, a signature fit for notarization
# (hardened runtime, timestamp). Otherwise ad-hoc, required on Apple silicon.
if [[ -n ${NVRIGHT_SIGN:-} ]]; then
    codesign --force --options runtime --timestamp --sign "$NVRIGHT_SIGN" "$app"
else
    codesign --force --deep --sign - "$app"
fi
plutil -lint "$app/Contents/Info.plist" >&2

if $install; then
    mkdir -p ~/Applications
    rm -rf ~/Applications/nvright.app
    lsregister=/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister
    # Moved, not copied, and the build's path forgotten, so Spotlight and
    # Launchpad list one nvright, not one per build.
    "$lsregister" -u "$PWD/$app" 2>/dev/null || true
    mv "$app" ~/Applications/
    # Register the document types and the nvright:// scheme with Launch Services.
    "$lsregister" -f ~/Applications/nvright.app
    # A script, not a symlink, so macOS finds the app bundle from the real path.
    bin=${NVRIGHT_BIN:-$HOME/.local/bin}
    mkdir -p "$bin"
    printf '#!/bin/sh\nexec "$HOME/Applications/nvright.app/Contents/MacOS/nvright" "$@"\n' > "$bin/nvright"
    chmod +x "$bin/nvright"
    echo "installed ~/Applications/nvright.app and $bin/nvright" >&2
    case ":$PATH:" in
        *":$bin:"*) ;;
        *) echo "note: $bin is not on your PATH" >&2 ;;
    esac
else
    echo "built $app" >&2
fi
