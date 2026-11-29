#!/usr/bin/env bash
# Builds target/Pica.app and target/Pica-macos-<arch>.zip (ADR-0016). With
# --universal the app runs on Apple silicon and Intel, which needs both Rust
# targets: rustup target add aarch64-apple-darwin x86_64-apple-darwin
set -euo pipefail

cd "$(dirname "$0")/.."
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)
target=${CARGO_TARGET_DIR:-target}

# The oldest macOS the property list below promises.
export MACOSX_DEPLOYMENT_TARGET=11.0

if [ "${1:-}" = "--universal" ]; then
  slices=()
  for triple in aarch64-apple-darwin x86_64-apple-darwin; do
    cargo build --release --locked -p pica --target "$triple"
    slices+=("$target/$triple/release/pica")
  done
  binary="$target/pica-universal"
  lipo -create -output "$binary" "${slices[@]}"
  arch=universal
else
  cargo build --release --locked -p pica
  binary="$target/release/pica"
  arch=$(uname -m)
fi

app="$target/Pica.app"
rm -rf "$app"
mkdir -p "$app/Contents/MacOS"
cp "$binary" "$app/Contents/MacOS/pica"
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
  <!-- Offered in "Open With", never as the default (ADR-0025). -->
  <key>CFBundleDocumentTypes</key>
  <array>
    <dict>
      <key>CFBundleTypeName</key><string>Image</string>
      <key>CFBundleTypeRole</key><string>Viewer</string>
      <key>LSHandlerRank</key><string>Alternate</string>
      <key>LSItemContentTypes</key>
      <array>
        <string>public.jpeg</string>
        <string>public.png</string>
        <string>public.heic</string>
        <string>public.heif</string>
        <string>public.tiff</string>
        <string>com.compuserve.gif</string>
        <string>com.microsoft.bmp</string>
        <string>org.webmproject.webp</string>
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
  <key>NSPhotoLibraryUsageDescription</key>
  <string>Pica shows the pictures in your photo library. It does not change them.</string>
</dict>
</plist>
PLIST
plutil -lint "$app/Contents/Info.plist"
codesign --force --sign - "$app"
codesign --verify --strict "$app"

zip="$target/Pica-macos-$arch.zip"
rm -f "$zip"
ditto -c -k --keepParent "$app" "$zip"
echo "built $app and $zip"
