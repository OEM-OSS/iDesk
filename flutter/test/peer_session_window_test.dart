import 'dart:convert';

import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:idesk/consts.dart';
import 'package:idesk/utils/multi_window_manager.dart';

void main() {
  const id = '123456789';

  test('window activation and duplicate tabs check the same peer ID', () {
    expect(sessionPeerForWindowCall(const MethodCall(kWindowEventActiveSession, id)),
        id);
    for (final method in [
      kWindowEventNewRemoteDesktop,
      kWindowEventNewViewCamera,
      kWindowEventNewFileTransfer,
      kWindowEventNewPortForward,
      kWindowEventNewTerminal,
      kWindowEventActiveDisplaySession,
    ]) {
      final args = jsonEncode({'id': id, 'display': 0});
      expect(sessionPeerForWindowCall(MethodCall(method, args)), id,
          reason: method);
    }
  });

  test('moving a known session and closing a window preserve the old session',
      () {
    final args = jsonEncode({'id': id, 'tab_window_id': 1, 'session_id': 'uuid'});
    expect(sessionPeerForWindowCall(MethodCall(kWindowEventNewRemoteDesktop, args)),
        isNull);
    expect(sessionPeerForWindowCall(const MethodCall('onDestroy')), isNull);
  });
}
