import 'dart:convert';

import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:idesk/consts.dart';
import 'package:idesk/utils/multi_window_manager.dart';

void main() {
  const id = '123456789';

  test('window activation and duplicate tabs preserve the opening scope', () {
    for (final method in [
      kWindowEventActiveSession,
      kWindowEventNewRemoteDesktop,
      kWindowEventNewViewCamera,
      kWindowEventNewFileTransfer,
      kWindowEventNewPortForward,
      kWindowEventNewTerminal,
      kWindowEventActiveDisplaySession,
    ]) {
      final args = jsonEncode({
        'id': id,
        'peerScope': '0:a',
        'display': 0,
        'isSharedPassword': true,
      });
      expect(sessionPeerForWindowCall(MethodCall(method, args)),
          (id: id, peerScope: '0:a'),
          reason: method);
    }
  });

  test('missing scope cannot silently adopt the receiving server', () {
    final args = jsonEncode({'id': id});
    final request = sessionPeerForWindowCall(
        MethodCall(kWindowEventNewRemoteDesktop, args));
    expect(request, (id: id, peerScope: ''));
  });

  test('moving a known session and closing a window skip new requests', () {
    final args = jsonEncode({'id': id, 'tab_window_id': 1, 'session_id': 'uuid'});
    expect(sessionPeerForWindowCall(MethodCall(kWindowEventNewRemoteDesktop, args)),
        isNull);
    expect(sessionPeerForWindowCall(const MethodCall('onDestroy')), isNull);
  });
}
