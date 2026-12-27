import 'package:flutter_test/flutter_test.dart';
import 'package:idesk/common/hbbs/hbbs.dart';
import 'package:idesk/models/peer_model.dart';

void main() {
  const guid = '53a6a065-e591-450f-9f93-62913f340310';
  final viewer = <String, dynamic>{
    'guid': guid, 'authorization_version': 1, 'rule': 3,
    'can_view': true, 'can_attach': false,
  };

  test('full control alone cannot connect or use, change or delegate a secret', () {
    final profile = AbProfile.fromJson(viewer);
    expect(profile.canWrite, isTrue);
    expect(profile.canAttach, isFalse);
    expect(profile.selector, isNull);
    expect(profile.canUseCredential, isFalse);
    expect(profile.canManageCredential, isFalse);
    expect(profile.canDelegate, isFalse);
    final connect = AbProfile.fromJson({...viewer, 'can_connect': true});
    expect(connect.selector, 'idesk-book-v1:$guid');
    expect(connect.canUseCredential, isFalse);
    final use = AbProfile.fromJson({...viewer, 'can_connect': true,
      'can_use_credential': true, 'can_delegate': true, 'rule': 1});
    expect(use.canUseCredential, isTrue);
    expect(use.canDelegate, isFalse);
    expect(use.canWrite, isFalse);
  });

  test('an unknown or cached profile cannot authorize a connection', () {
    expect(AbProfile(guid, 'cached', '', '', 3).selector, isNull);
    for (final changes in [
      {'authorization_version': 2}, {'can_view': false},
      {'guid': 'bad'}, {'rule': 4}, {'authorization_version': null},
    ]) {
      expect(AbProfile.fromJson({...viewer, 'can_connect': true, ...changes})
          .selector, isNull);
    }
    final legacy = AbProfile.fromJson({'guid': guid, 'rule': 3,
      'info': {'password': 'old-default'}});
    expect(legacy.selector, 'idesk-book-manual');
    expect(legacy.canUseCredential, isFalse);
    expect(legacy.canManageCredential, isFalse);
  });

  test('no shared password or first hash survives copying or serialization', () {
    final data = <String, dynamic>{
      'id': '123456', 'password': 'old-value', 'hash': 'old-digest',
      'has_credential': true, 'has_override': true,
    };
    final peer = Peer.copy(Peer.fromBook(data, personal: false));
    expect(peer.hasCredential && peer.hasOverride, isTrue);
    expect(peer.hash, isEmpty);
    expect(peer.toJson(), isNot(contains('password')));
    expect(peer.toCustomJson(includingHash: false), isNot(contains('hash')));
    expect(Peer.fromBook(data, personal: true).hash, 'old-digest');
  });
}
