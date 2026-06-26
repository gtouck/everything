#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."           # ui/
swift build -c release
APP="build/MacEverythingUI.app"
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp Resources/Info.plist "$APP/Contents/Info.plist"
cp ".build/release/MacEverythingUI" "$APP/Contents/MacOS/MacEverythingUI"
# 若已生成 AppIcon.icns 则拷入（Task 见 README 图标说明，此处可选）
[ -f Resources/AppIcon.icns ] && cp Resources/AppIcon.icns "$APP/Contents/Resources/AppIcon.icns" || true
echo "Built $APP"
