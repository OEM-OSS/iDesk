import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:idesk/generated_bridge.dart';
import 'package:idesk/mobile/widgets/floating_mouse_widgets.dart';
import 'package:idesk/models/input_model.dart';
import 'package:idesk/models/model.dart';
import 'package:idesk/models/platform_model.dart';

class _Input extends Fake implements InputModel {}

class _FFI extends Fake implements FFI {}

class _Binding extends Fake implements IDeskImpl {
  final options = <String, String>{};

  @override
  String getLocalFlutterOption({required String k, dynamic hint}) =>
      options[k] ?? '';

  @override
  Future<void> setLocalFlutterOption(
      {required String k, required String v, dynamic hint}) async {
    options[k] = v;
  }
}

Widget _overlay(Widget child) =>
    MaterialApp(home: SafeArea(child: Stack(children: [child])));

void main() {
  testWidgets('the wheel fits beside a landscape cutout', (tester) async {
    tester.view.physicalSize = const Size(900, 400);
    tester.view.devicePixelRatio = 1;
    tester.view.padding = const FakeViewPadding(left: 44);
    addTearDown(tester.view.reset);
    await tester.pumpWidget(_overlay(FloatingWheel(
      inputModel: _Input(),
      cursorModel: CursorModel(WeakReference(_FFI())),
    )));
    await tester.pump();
    expect(tester.getRect(find.byType(FloatingWheel)),
        const Rect.fromLTWH(825, 119, 50, 162));
  });

  testWidgets('restore only the overflowing axis without saving a temporary fit',
      (tester) async {
    tester.view.physicalSize = const Size(400, 900);
    tester.view.devicePixelRatio = 1;
    tester.view.padding = const FakeViewPadding(top: 52);
    addTearDown(tester.view.reset);
    const key = 'rp-mouse-btn-pos';
    const saved = '{"x":220.0,"y":845.0}';
    final binding = _Binding()..options[key] = saved;
    platformFFI.setBindingForTesting(binding);
    await tester.pumpWidget(_overlay(FloatingLeftRightButton(
      isLeft: false,
      inputModel: _Input(),
      cursorModel: CursorModel(WeakReference(_FFI())),
    )));
    await tester.pump();
    expect(tester.getRect(find.byType(FloatingLeftRightButton)),
        const Rect.fromLTWH(220, 845, 55, 40));
    await tester.pumpWidget(const SizedBox.shrink());
    expect(binding.options[key], saved);
  });
}
