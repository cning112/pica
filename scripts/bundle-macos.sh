#!/usr/bin/env bash
# Builds target/Pica.app and target/Pica-macos-<arch>.zip (ADR-0016).
set -euo pipefail

cd "$(dirname "$0")/.."
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)
target=${CARGO_TARGET_DIR:-target}

cargo build --release --locked -p pica

app="$target/Pica.app"
rm -rf "$app"
mkdir -p "$app/Contents/MacOS"
cp "$target/release/pica" "$app/Contents/MacOS/pica"
cat > "$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>Pica</string>
  <key>CFBundleDisplayName</key><string>Pica</string>
  <key>CFBundleIdentifier</key><string>io.github.cning112.pica</string>
  <key>CFBundleExecutable</key><string>pica</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>$version</string>
  <key>CFBundleVersion</key><string>$version</string>
  <key>LSMinimumSystemVersion</key><string>11.0</string>
  <key>LSApplicationCategoryType</key><string>public.app-category.photography</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSPhotoLibraryUsageDescription</key>
  <string>Pica shows the pictures in your photo library. It does not change them.</string>
</dict>
</plist>
PLIST
plutil -lint "$app/Contents/Info.plist"
codesign --force --sign - "$app"
codesign --verify --strict "$app"

zip="$target/Pica-macos-$(uname -m).zip"
rm -f "$zip"
ditto -c -k --keepParent "$app" "$zip"
echo "built $app and $zip"
