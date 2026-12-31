import 'dart:ui' show Offset;

import 'package:flutter_test/flutter_test.dart';
import 'package:idesk/models/wheel_page_scroll.dart';

void main() {
  test('page scrolling corrects only the Windows x64 overflow', () {
    const down = Offset(0, -2147483648 / 1.5);
    expect(pageScrollTurnedBack(down, true), -down);
    const right = Offset(-2147483648 / 120 / 8, 0);
    expect(pageScrollTurnedBack(right, true), -right);
    const arm64 = Offset(0, 2147483647);
    expect(pageScrollTurnedBack(arm64, false), arm64);
    const maxLineScroll = Offset(0, -32768 / 120 * 3333);
    expect(pageScrollTurnedBack(maxLineScroll, true), maxLineScroll);
  });
}
