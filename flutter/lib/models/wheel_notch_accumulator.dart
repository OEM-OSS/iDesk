import 'dart:ui' show Offset;

/// Collects partial wheel events as fractions of a notch, independent of DPI.
class WheelNotchAccumulator {
  WheelNotchAccumulator({double maxNotches = 10}) : _maxNotches = maxNotches;

  static const double _epsilon = 1e-6;
  final double _maxNotches;
  var _pending = Offset.zero;
  var _last = Offset.zero;

  /// Null keeps the caller's usual wheel handling and burst acceleration.
  ({int x, int y})? add(Offset delta, double notch) {
    if (!notch.isFinite || notch <= 0) return null;
    final horizontal = delta.dx.abs() > delta.dy.abs();
    final amount = (horizontal ? delta.dx : delta.dy) / notch;
    if (amount == 0) return (x: 0, y: 0);

    // On reversal discard only the pending fraction on the moving axis.
    final last = horizontal ? _last.dx : _last.dy;
    var pending = horizontal ? _pending.dx : _pending.dy;
    if (amount * last < 0) pending = 0;
    _last = horizontal ? Offset(amount, _last.dy) : Offset(_last.dx, amount);

    final fallback =
        (amount.abs() - 1).abs() < _epsilon || amount.abs() > _maxNotches;
    var steps = 0;
    if (!fallback) {
      pending += amount;
      // Round at half a notch. A remainder after rounding must never send a
      // step opposite to the direction in which the wheel is turning.
      if (pending * amount > 0) {
        steps = (pending + pending.sign * _epsilon).round();
        pending -= steps;
      }
      if (pending.abs() < _epsilon) pending = 0;
    }
    _pending = horizontal
        ? Offset(pending, _pending.dy)
        : Offset(_pending.dx, pending);
    if (fallback) return null;
    return horizontal ? (x: steps, y: 0) : (x: 0, y: steps);
  }

  void reset() {
    _pending = Offset.zero;
    _last = Offset.zero;
  }
}
