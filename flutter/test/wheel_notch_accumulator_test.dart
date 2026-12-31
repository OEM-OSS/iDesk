import 'dart:ui' show Offset;

import 'package:flutter_test/flutter_test.dart';
import 'package:idesk/models/wheel_notch_accumulator.dart';

void main() {
  test('eight events of 15/120 per notch yield one step on X11 and Windows', () {
    for (final notch in [53.0, 100 / 1.5]) {
      final acc = WheelNotchAccumulator();
      final steps =
          List.generate(16, (_) => acc.add(Offset(0, notch / 8), notch));
      expect(steps.map((step) => step!.y),
          [0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0]);
      expect(steps.every((step) => step!.x == 0), isTrue);
    }
  });

  test('full notches preserve the pending fraction and use burst handling', () {
    final acc = WheelNotchAccumulator();
    const eighth = Offset(0, 53 / 8);
    for (var i = 0; i < 3; i++) {
      expect(acc.add(eighth, 53), (x: 0, y: 0));
    }
    expect(acc.add(const Offset(0, 53), 53), isNull);
    expect(acc.add(eighth, 53), (x: 0, y: 1));
    expect(acc.add(const Offset(0, 106), 53), (x: 0, y: 2));
    expect(acc.add(const Offset(0, -53), 53), isNull);
    expect(acc.add(const Offset(0, -2147483648), 100), isNull);
  });

  test('accelerated Android wheel events retain single-step handling', () {
    final acc = WheelNotchAccumulator(maxNotches: 1);
    final steps = List.generate(8, (_) => acc.add(const Offset(0, 8), 64));
    expect(steps.map((step) => step!.y), [0, 0, 0, 1, 0, 0, 0, 0]);
    expect(acc.add(const Offset(0, 256), 64), isNull);
  });

  test('each event moves only its dominant axis', () {
    final acc = WheelNotchAccumulator();
    final steps =
        List.generate(8, (_) => acc.add(const Offset(53 / 4, 53 / 16), 53));
    expect(steps.fold<int>(0, (sum, step) => sum + step!.x), 2);
    expect(steps.every((step) => step!.y == 0), isTrue);
  });

  test('reversing drops the remainder even after a different axis moves', () {
    final acc = WheelNotchAccumulator();
    const eighth = Offset(0, 53 / 8);
    final steps = [
      for (var i = 0; i < 4; i++) acc.add(eighth, 53),
      acc.add(const Offset(53, 0), 53),
      acc.add(const Offset(0, -53 / 2), 53),
      for (var i = 0; i < 4; i++) acc.add(-eighth, 53),
    ];
    expect(steps.map((step) => step?.y), [0, 0, 0, 1, null, -1, 0, 0, 0, 0]);
  });

  test('DPI changes preserve fractions while re-entering clears them', () {
    final acc = WheelNotchAccumulator();
    expect(acc.add(const Offset(25, 0), 100), (x: 0, y: 0));
    expect(acc.add(const Offset(10, 0), 40), (x: 1, y: 0));
    acc.reset();
    expect(acc.add(const Offset(20, 0), 40), (x: 1, y: 0));
    expect(acc.add(const Offset(0, 4), 0), isNull);
  });
}
