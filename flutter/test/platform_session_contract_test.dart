// Keep host-side lifecycle contracts testable without an Android VM or Win32 runner.
import 'dart:io';

import 'package:flutter_test/flutter_test.dart';

String source(String path) => File(path).readAsStringSync();

String between(String text, String start, String end) {
  final first = text.indexOf(start);
  expect(first, greaterThanOrEqualTo(0), reason: start);
  final last = text.indexOf(end, first + start.length);
  expect(last, greaterThan(first), reason: end);
  return text.substring(first, last);
}

void main() {
  const kotlin = 'android/app/src/main/kotlin';
  const app = '$kotlin/com/idesk/tunnel';

  test('Android service teardown cannot retire a replacement or the NDK context', () {
    final ffi = source('../libs/scrap/src/android/ffi.rs');
    expect(source('$kotlin/ffi.kt'), contains('external fun releaseService(ctx: Context)'));
    final service = source('$app/MainService.kt');
    expect(between(service, 'override fun onDestroy()', 'super.onDestroy()'),
        contains('FFI.releaseService(this)'));
    final release = between(ffi, 'fn Java_ffi_FFI_releaseService(', 'fn main_service_context(');
    expect(release, contains('is_same_object('));
    expect(release, contains('*current = None'));
    expect(between(ffi, 'fn Java_ffi_FFI_init(', 'fn Java_ffi_FFI_releaseService('),
        isNot(contains('init_ndk_context(')));
    expect(between(ffi, 'fn Java_ffi_FFI_onAppStart(', 'fn call_document_storage('),
        contains('init_ndk_context('));
    final clipboard = between(ffi, 'fn Java_ffi_FFI_onClipboardUpdate(',
        'fn Java_ffi_FFI_setFrameRawEnable(');
    expect(clipboard, contains('data.is_null() || len < 2'));
  });

  test('Activity replies once per method and releases only its own channel', () {
    final activity = source('$app/MainActivity.kt');
    for (final entry in [
      ('cancel_notification', '"enable_soft_keyboard"'),
      ('on_voice_call_started', '"on_voice_call_closed"'),
      ('on_voice_call_closed', 'else ->'),
    ]) {
      final arm = between(activity, '"${entry.$1}" ->', entry.$2);
      expect('result.success(true)'.allMatches(arm), hasLength(1));
      expect(arm, isNot(contains('else {')));
    }
    final destroy = between(activity, 'override fun onDestroy()', 'super.onDestroy()');
    expect(destroy, contains('flutterMethodChannel === ownedChannel'));
    expect(destroy, contains('flutterMethodChannel = null'));
    final service = source('$app/MainService.kt');
    expect(service, isNot(contains('lateinit var notificationBuilder')));
    expect('val notification = newNotification()'.allMatches(service), hasLength(5));
    expect(service, contains('return NotificationCompat.Builder(this, notificationChannel)'));
  });

  test('host method channel completes calls even without mouse arguments', () {
    final runner = source('windows/runner/flutter_window.cpp');
    final handler = between(runner, 'channel.SetMethodCallHandler(', 'DesktopMultiWindowSet');
    expect(handler, contains('result->NotImplemented()'));
    expect(between(handler, 'arguments == nullptr', '*arguments'), contains('return;'));
  });

  test('both desktop dispatch paths carry the token and book prompts cannot remember', () {
    final common = source('lib/common.dart');
    expect(between(common, 'await connectMainDesktop(', 'await iDeskWinManager.call('),
        contains('connToken: connToken'));
    expect('connToken: connToken'.allMatches(
        between(common, 'connectMainDesktop(String id,', 'connect(BuildContext')), hasLength(5));
    final tabs = source('lib/desktop/pages/remote_tab_page.dart');
    for (final map in ['params', 'args']) {
      expect(tabs, contains("connToken: $map['connToken']"));
    }
    expect(source('lib/desktop/pages/remote_page.dart'), contains('connToken: widget.connToken'));
    final dialog = source('lib/common/widgets/dialog.dart');
    expect(between(dialog, 'final canRemember =', 'var rememberPassword'),
        contains("key: 'book_selector'"));
    expect(RegExp(r'if \(canRemember\)\s+rememberWidget\(').hasMatch(dialog), isTrue);
  });
}
