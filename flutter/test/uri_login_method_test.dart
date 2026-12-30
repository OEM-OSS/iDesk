import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart' hide isLinux;
import 'package:idesk/common.dart'
    show handleUriLink, isLinux, isWeb, listenUniLinks, recentConnectionId,
        shortcutMatchesScope, terminalLoginMethod, urlLinkToCmdArgs;

void main() {
  test('admin intent follows only the current terminal request', () {
    expect(terminalLoginMethod('', true), 'terminal-admin');
    expect(terminalLoginMethod('', false), '');
    expect(terminalLoginMethod('request-approval', true),
        'terminal-admin-request-approval');
    expect(terminalLoginMethod('request-approval', false), 'request-approval');
  });

  test('desktop shortcuts need the original server, not the original epoch', () {
    final a = 'a' * 64;
    final b = 'b' * 64;
    expect(shortcutMatchesScope(a, '1:$a'), isTrue);
    expect(shortcutMatchesScope(a, '25:$a'), isTrue);
    expect(shortcutMatchesScope(a, '1:$b'), isFalse);
    expect(shortcutMatchesScope(a, ''), isFalse);
    expect(shortcutMatchesScope('', '1:'), isFalse);
    expect(urlLinkToCmdArgs(Uri.parse('idesk://connect-scoped/123456?peer-scope=$a')),
        ['--connect-scoped', '123456', a]);
    expect(urlLinkToCmdArgs(Uri.parse('idesk://connect-scoped/123456')), isNull);
  });

  test('recent connections keep dots and case on cold and warm starts', () {
    expect(recentConnectionId(r'C:\Users\Test User\192.168.0.25.iDesk', 'iDesk'),
        '192.168.0.25');
    expect(recentConnectionId('My.Peer.idesk.idesk', 'iDesk'), 'My.Peer.idesk');
    expect(recentConnectionId('PeerName', 'iDesk'), 'PeerName');
    expect(recentConnectionId('.idesk', 'iDesk'), isNull);
    expect(recentConnectionId(r'C:\temp\--password.idesk', 'iDesk'), isNull);
    final args = urlLinkToCmdArgs(Uri.parse('idesk://play/Desk%C3%A9.idesk'));
    expect(recentConnectionId(args![1], 'iDesk'), 'Deské');
  });

  test('a malformed incoming link stays out of the error log', () async {
    const link = 'idesk://demo:invalid/connect?label=review-sample';
    const channel = EventChannel('uni_links/events');
    final messenger =
        TestWidgetsFlutterBinding.ensureInitialized().defaultBinaryMessenger;
    messenger.setMockStreamHandler(
      channel,
      MockStreamHandler.inline(onListen: (_, events) => events.success(link)),
    );
    addTearDown(() => messenger.setMockStreamHandler(channel, null));
    await expectLater(() async {
      final sub = listenUniLinks()!;
      await Future<void>.delayed(Duration.zero);
      await sub.cancel();
    },
        prints(allOf(
            contains('FormatException'), isNot(contains('review-sample')))));
  }, skip: isLinux || isWeb);

  test('missing payloads do not reach configuration or connection handlers', () {
    for (final type in ['config', 'password', 'connect', 'terminal-admin']) {
      for (final path in ['', '/', '?relay=true']) {
        expect(urlLinkToCmdArgs(Uri.parse('idesk://$type$path')), isNull);
      }
    }
    expect(urlLinkToCmdArgs(Uri.parse('idesk://connection/new/')), isNull);
    expect(urlLinkToCmdArgs(Uri.parse('idesk://rdp/--password')), isNull);
    expect(
        urlLinkToCmdArgs(
            Uri.parse('idesk://connect/123456789?switch_uuid=--terminal-admin')),
        isNull);
    expect(urlLinkToCmdArgs(Uri.parse('idesk://connection/new/123456789')),
        ['--connect', '123456789']);
    expect(urlLinkToCmdArgs(Uri.parse('idesk://')), isEmpty);
  });

  test('forwarded connections and legacy Base64 keys survive one decode', () {
    for (final key in ['a+b/=', 'a%2Bb%2F%3D']) {
      expect(
          urlLinkToCmdArgs(Uri.parse('idesk://connect/123456@host?key=$key')),
          ['--connect', '123456@host?key=a+b/=']);
    }
    expect(
        urlLinkToCmdArgs(Uri.parse('idesk://connect/123456%2Fr@host%3Fkey=a+b%2F='
            '?password=a+%2B%26%25%23%3F&relay=true')),
        ['--connect', '123456/r@host?key=a+b/=', '--password', 'a +&%#?', '--relay']);
    expect(urlLinkToCmdArgs(Uri.parse('idesk://connect/%2D%2Dpassword')), isNull);
    expect(urlLinkToCmdArgs(Uri.parse('idesk://connect/%FF')), isNull);
  });

  test('malformed URI query data is ignored', () {
    expect(handleUriLink(uriString: 'idesk://connect/123456789?key=%FF'),
        isFalse);
  });

  test('missing command values are rejected before launching a session', () {
    for (final args in [
      ['--connect'],
      ['--connect', '--relay'],
      ['--file-transfer', ''],
      ['--terminal-admin'],
      ['--terminal-admin', '123456789', '--password'],
      ['--connect', '123456789', '--switch_uuid'],
    ]) {
      expect(handleUriLink(cmdArgs: args), isFalse);
    }
  });

  test('links for other applications are ignored', () {
    for (final scheme in ['https', 'other']) {
      expect(urlLinkToCmdArgs(Uri.parse('$scheme://connect/123456789')), isNull);
    }
  });

  test('request-approval links preserve their connection type', () {
    for (final type in [
      'connect',
      'play',
      'file-transfer',
      'view-camera',
      'port-forward',
      'rdp',
      'terminal',
      'terminal-admin',
    ]) {
      expect(
        urlLinkToCmdArgs(
            Uri.parse('idesk://$type/123456789?request-approval=true')),
        ['--$type', '123456789', '--request-approval'],
      );
    }
    expect(
      urlLinkToCmdArgs(Uri.parse('idesk://123456789?request-approval=true')),
      ['--connect', '123456789', '--request-approval'],
    );
  });

  test('omitted and empty passwords retain automatic login', () {
    expect(urlLinkToCmdArgs(Uri.parse('idesk://123456789')),
        ['--connect', '123456789']);
    for (final query in ['password=', 'password=&request-approval=false']) {
      expect(urlLinkToCmdArgs(Uri.parse('idesk://123456789?$query')),
          ['--connect', '123456789', '--password', '']);
    }
  });

  test('request-approval ignores an explicit password in either order', () {
    for (final query in [
      'password=provided&request-approval=true',
      'request-approval=true&password=provided',
    ]) {
      expect(urlLinkToCmdArgs(Uri.parse('idesk://123456789?$query')),
          ['--connect', '123456789', '--request-approval']);
    }
  });
}
