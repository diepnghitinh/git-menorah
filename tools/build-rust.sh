#!/usr/bin/env bash
#
# Đóng gói GitMenorah bản Rust (Tauri): vỏ app, máy chủ Git, agentd và AI Hub nằm chung một tệp chạy.
#
#   tools/build-rust.sh --platform=macosx              # .app + .dmg + .zip, theo chip máy đang build
#   tools/build-rust.sh --platform=macosx --arch=x64   # cần rustup target x86_64-apple-darwin
#   tools/build-rust.sh --platform=windows             # thư mục chạy liền + .zip (chạy trên Windows)
#
# Kết quả nằm ở tools/git-desktop/dist/. Mã Rust ở tools/git-desktop/rust/ — đọc đầu
# rust/desktop/src/main.rs.
#
# Gói gồm tệp chạy + Resources: app/ (vỏ giao diện), tools/ (git.html, review.html, ui/),
# node_modules/@xterm và monaco-editor/min. Các tệp tĩnh chép NGUYÊN TRẠNG lúc build: sửa trang
# thì build lại. Node chỉ cần lúc build (npm ci để lấy xterm + Monaco), app chạy không cần Node,
# Go hay Electron.
#
# Build cho macOS phải chạy trên macOS (codesign, hdiutil). Build cho Windows phải chạy trên
# Windows (Git Bash) với toolchain MSVC — chưa dựng chéo từ macOS.
#
# Ký số: macOS chỉ ký ad-hoc, Windows không ký — xem ghi chú ở tools/build-git.sh.

set -euo pipefail

TOOLS="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
APP_DIR="$TOOLS/git-desktop"
RUST="$APP_DIR/rust"
DIST="$APP_DIR/dist"
NAME="GitMenorah"
BUNDLE_ID="vn.christian.gitmenorah"

usage() { sed -n '3,7p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//'; }
die() { printf '\033[31m✗ %s\033[0m\n' "$*" >&2; exit 1; }
step() { printf '\033[36m▸ %s\033[0m\n' "$*"; }

PLATFORM="" ARCH=""
for a in "$@"; do
  case "$a" in
    --platform=*) PLATFORM="${a#*=}" ;;
    --arch=*) ARCH="${a#*=}" ;;
    -h|--help) usage; exit 0 ;;
    *) usage; die "Cờ lạ: $a" ;;
  esac
done

case "$PLATFORM" in
  macosx|macos|mac) PLATFORM=macosx ;;
  windows|win) PLATFORM=windows ;;
  "") usage; die "Thiếu --platform=macosx|windows" ;;
  *) die "--platform phải là macosx hoặc windows (nhận: $PLATFORM)" ;;
esac

host_arch() { case "$(uname -m)" in arm64|aarch64) echo arm64 ;; *) echo x64 ;; esac; }
[[ -z "$ARCH" ]] && ARCH="$(host_arch)"
case "$PLATFORM:$ARCH" in
  macosx:arm64|macosx:x64|macosx:universal|windows:x64|windows:arm64) ;;
  *) die "--arch=$ARCH không dùng được cho $PLATFORM" ;;
esac

case "$(uname -s)" in
  Darwin) HOST=macosx ;;
  MINGW*|MSYS*|CYGWIN*) HOST=windows ;;
  *) HOST=other ;;
esac
[[ "$PLATFORM" == "$HOST" ]] || die "Build cho $PLATFORM phải chạy trên chính $PLATFORM (máy này: $(uname -s))."

command -v cargo >/dev/null || die "Chưa có Rust — cài tại https://rustup.rs."
for f in git.html review.html; do [[ -f "$TOOLS/$f" ]] || die "Không thấy tools/$f"; done
[[ -d "$TOOLS/ui" ]] || die "Không thấy tools/ui"

# ─── Phụ thuộc giao diện (xterm, Monaco) ─────────────────────────────────────
cd "$APP_DIR"
if [[ ! -d node_modules/@xterm/xterm || ! -d node_modules/monaco-editor/min ]]; then
  command -v npm >/dev/null || die "Chưa có npm — cần để tải xterm và Monaco (chỉ lúc build)."
  step "Tải xterm + Monaco (npm ci)"
  npm ci --no-audit --no-fund
fi

# Một nguồn version duy nhất: rust/desktop/Cargo.toml (package.json và tauri.conf.json phải khớp).
VERSION="$(sed -n 's/^version *= *"\(.*\)"/\1/p' "$RUST/desktop/Cargo.toml" | head -1)"
[[ -n "$VERSION" ]] || die "Không đọc được version ở rust/desktop/Cargo.toml"
for f in "$APP_DIR/package.json" "$RUST/desktop/tauri.conf.json"; do
  grep -q "\"version\": \"$VERSION\"" "$f" || die "Version ở ${f#$TOOLS/} không phải $VERSION"
done
REV="$(git -C "$TOOLS" rev-parse --short HEAD 2>/dev/null || echo nogit)"
[[ -n "$(git -C "$TOOLS" status --porcelain -- git.html review.html ui git-desktop 2>/dev/null)" ]] && REV="$REV+dirty"

# ─── Dựng tệp chạy ───────────────────────────────────────────────────────────
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$RUST/target}"
triple() { # $1 arch
  case "$PLATFORM:$1" in
    macosx:arm64) echo aarch64-apple-darwin ;;
    macosx:x64) echo x86_64-apple-darwin ;;
    windows:x64) echo x86_64-pc-windows-msvc ;;
    windows:arm64) echo aarch64-pc-windows-msvc ;;
  esac
}
EXE="gitmenorah"; [[ "$PLATFORM" == windows ]] && EXE="gitmenorah.exe"
build_one() { # $1 arch → in ra đường dẫn tệp chạy
  local out
  if [[ "$1" == "$(host_arch)" ]]; then
    cargo build --release --locked --manifest-path "$RUST/desktop/Cargo.toml" >&2 || die "cargo build hỏng"
    out="$CARGO_TARGET_DIR/release/$EXE"
  else
    local t; t="$(triple "$1")"
    cargo build --release --locked --manifest-path "$RUST/desktop/Cargo.toml" --target "$t" >&2 \
      || die "cargo build --target $t hỏng (thiếu target? rustup target add $t)"
    out="$CARGO_TARGET_DIR/$t/release/$EXE"
  fi
  [[ -f "$out" ]] || die "Không thấy $out"
  echo "$out"
}

step "Dựng $NAME $VERSION ($REV) cho $PLATFORM-$ARCH"
if [[ "$ARCH" == universal ]]; then
  A="$(build_one arm64)"; B="$(build_one x64)"
  BIN="$CARGO_TARGET_DIR/release/$EXE-universal"
  lipo -create -output "$BIN" "$A" "$B"
else
  BIN="$(build_one "$ARCH")"
fi

# ─── Gom Resources ───────────────────────────────────────────────────────────
copy_resources() { # $1 thư mục Resources
  local r="$1"
  mkdir -p "$r/tools" "$r/node_modules/@xterm" "$r/node_modules/monaco-editor"
  cp -R "$APP_DIR/app" "$r/"
  cp "$TOOLS/git.html" "$TOOLS/review.html" "$r/tools/"
  cp -R "$TOOLS/ui" "$r/tools/"
  for m in xterm addon-fit addon-unicode11 addon-web-links; do
    cp -R "$APP_DIR/node_modules/@xterm/$m" "$r/node_modules/@xterm/"
  done
  cp -R "$APP_DIR/node_modules/monaco-editor/min" "$APP_DIR/node_modules/monaco-editor/LICENSE" "$r/node_modules/monaco-editor/"
  printf '%s\n' "$REV" > "$r/revision.txt"
}

mkdir -p "$DIST"
BASE="GitMenorah-$VERSION-$PLATFORM-$ARCH"

if [[ "$PLATFORM" == macosx ]]; then
  OUT_DIR="$DIST/$NAME-darwin-$ARCH"
  APP="$OUT_DIR/$NAME.app"
  step "Gom $NAME.app"
  rm -rf "$OUT_DIR"
  mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
  cp "$BIN" "$APP/Contents/MacOS/$NAME"
  chmod 755 "$APP/Contents/MacOS/$NAME"
  cp "$APP_DIR/icon/icon.icns" "$APP/Contents/Resources/icon.icns"
  copy_resources "$APP/Contents/Resources"
  printf 'APPL????' > "$APP/Contents/PkgInfo"
  cat > "$APP/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDevelopmentRegion</key><string>en</string>
  <key>CFBundleDisplayName</key><string>$NAME</string>
  <key>CFBundleExecutable</key><string>$NAME</string>
  <key>CFBundleIconFile</key><string>icon.icns</string>
  <key>CFBundleIdentifier</key><string>$BUNDLE_ID</string>
  <key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
  <key>CFBundleName</key><string>$NAME</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>$VERSION</string>
  <key>CFBundleVersion</key><string>$VERSION</string>
  <key>LSApplicationCategoryType</key><string>public.app-category.developer-tools</string>
  <key>LSMinimumSystemVersion</key><string>11.0</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSSupportsAutomaticGraphicsSwitching</key><true/>
  <key>NSHumanReadableCopyright</key><string>InChurch.app</string>
  <key>NSAppleEventsUsageDescription</key><string>A program you run in a GitMenorah terminal wants to control another app.</string>
  <key>NSDesktopFolderUsageDescription</key><string>A program you run in a GitMenorah terminal wants to use files on your Desktop.</string>
  <key>NSDocumentsFolderUsageDescription</key><string>A program you run in a GitMenorah terminal wants to use files in Documents.</string>
  <key>NSDownloadsFolderUsageDescription</key><string>A program you run in a GitMenorah terminal wants to use files in Downloads.</string>
  <key>NSRemovableVolumesUsageDescription</key><string>A program you run in a GitMenorah terminal wants to use files on a removable volume.</string>
  <key>NSNetworkVolumesUsageDescription</key><string>A program you run in a GitMenorah terminal wants to use files on a network volume.</string>
</dict>
</plist>
EOF
  step "Ký ad-hoc"
  codesign --force --deep --sign - "$APP"
  codesign --verify --deep --strict "$APP"

  step "Nén .zip và .dmg"
  rm -f "$DIST/$BASE.zip" "$DIST/$BASE.dmg"
  ditto -c -k --sequesterRsrc --keepParent "$APP" "$DIST/$BASE.zip"
  DMG_SRC="$(mktemp -d)"
  ditto "$APP" "$DMG_SRC/$NAME.app"
  ln -s /Applications "$DMG_SRC/Applications"
  hdiutil create -quiet -volname "$NAME" -srcfolder "$DMG_SRC" -ov -format ULFO "$DIST/$BASE.dmg"
  rm -rf "$DMG_SRC"
  ARTIFACTS=("$DIST/$BASE.dmg" "$DIST/$BASE.zip" "$APP")
else
  OUT_DIR="$DIST/$NAME-win32-$ARCH"
  step "Gom thư mục chạy"
  rm -rf "$OUT_DIR"
  mkdir -p "$OUT_DIR/resources"
  cp "$BIN" "$OUT_DIR/$NAME.exe"
  copy_resources "$OUT_DIR/resources"
  step "Nén .zip"
  rm -f "$DIST/$BASE.zip"
  if command -v zip >/dev/null; then
    (cd "$DIST" && zip -qry "$BASE.zip" "$(basename "$OUT_DIR")")
  else
    powershell.exe -NoProfile -Command "Compress-Archive -Path '$OUT_DIR' -DestinationPath '$DIST/$BASE.zip' -Force"
  fi
  ARTIFACTS=("$DIST/$BASE.zip" "$OUT_DIR/$NAME.exe")
fi

printf '\n\033[32m✓ Xong\033[0m\n'
for f in "${ARTIFACTS[@]}"; do
  printf '  %-8s %s\n' "$(du -sh "$f" | cut -f1)" "${f#$TOOLS/}"
done
