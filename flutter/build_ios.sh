#!/usr/bin/env bash
# https://docs.flutter.dev/deployment/ios
# flutter build ipa --release --obfuscate --split-debug-info=./split-debug-info
# no obfuscate, because no easy to check errors
repo_root="$(cd "$(dirname "$0")/.." && pwd)"
flutter_root="$(dirname "$(dirname "$(command -v flutter)")")"
git -C "$flutter_root" apply "$repo_root/.github/patches/flutter_3.24.4_dropdown_menu_enableFilter.diff"
flutter build ipa --release
