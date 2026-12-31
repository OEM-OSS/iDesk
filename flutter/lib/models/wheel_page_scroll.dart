import 'dart:io' show Platform;
import 'dart:ui' show Offset;

import 'package:flutter/foundation.dart' show kIsWeb, visibleForTesting;

Offset windowsWheelDelta(Offset delta) => !kIsWeb && Platform.isWindows
    ? pageScrollTurnedBack(delta, Platform.version.contains('"windows_x64"'))
    : delta;

// Flutter converts WHEEL_PAGESCROLL to INT_MIN on Windows x64 and INT_MAX on
// arm64. Even 1/120 notch at 800% scaling exceeds any normal line delta.
@visibleForTesting
Offset pageScrollTurnedBack(Offset delta, bool x64) {
  const overflowed = 2147483648 / 120 / 8;
  return x64 && delta.distance >= overflowed ? -delta : delta;
}
