import 'dart:async';
import 'dart:convert';

import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:idesk/common.dart';
import 'package:idesk/common/widgets/address_book.dart';
import 'package:idesk/common/widgets/autocomplete.dart';
import 'package:idesk/common/widgets/peer_card.dart';
import 'package:idesk/consts.dart';
import 'package:idesk/generated_bridge.dart';
import 'package:idesk/models/ab_model.dart';
import 'package:idesk/models/peer_model.dart';
import 'package:idesk/models/peer_tab_model.dart';
import 'package:idesk/models/platform_model.dart';

class _Context extends Fake implements BuildContext {}

class _Binding extends Fake implements IDeskImpl {
  String token = 'first';
  String scope = '1:server';
  String api = 'https://example.com';
  String personal = 'mine';
  String preference = '';
  String cache = '';
  bool saveCache = true;
  bool canForget = true;
  String localHash = 'previous';
  String syncTag = 'original-tag';
  final tags = <String, List<String>>{};
  int forgetCalls = 0;
  Completer<void>? pendingWrite;
  Completer<void>? writeStarted;
  String firstName = 'Team';
  String secondName = 'Team';
  bool fixed = false;
  bool truncated = false;
  bool splitPages = false;
  bool secondPageFails = false;
  int peerCount = 1;
  int failedPeerPage = 0;
  bool failTags = false;
  int currentUserStatus = 200;
  String? deniedPath;
  Completer<void>? legacyStarted;
  Completer<void>? legacyContinue;
  final cleared = <String>[];
  String? checkedScope;
  Completer<String>? pendingId;
  final writes = <String>[];
  final onlineScopes = <String>[];
  Completer<String>? nextServer;

  String get account => jsonEncode([api, 'example.com']);

  @override
  Future<void> queryOnlines({
    required List<String> ids,
    required String peerScope,
    dynamic hint,
  }) async {
    onlineScopes.add(peerScope);
  }

  @override
  String translate(
          {required String name, required String locale, dynamic hint}) =>
      name;

  @override
  String mainGetLocalOption({required String key, dynamic hint}) =>
      switch (key) {
        'access_token' => token,
        'peer-scope' => scope,
        'account-scope' => account,
        kOptionEnableFlutterHttpOnRust => 'Y',
        _ => '',
      };

  @override
  String getLocalFlutterOption({required String k, dynamic hint}) =>
      k == kOptionCurrentAbName ? preference : '';

  @override
  Future<void> setLocalFlutterOption(
      {required String k, required String v, dynamic hint}) async {
    if (k == kOptionCurrentAbName) preference = v;
  }

  @override
  bool mainIsOptionFixed({required String key, dynamic hint}) =>
      fixed && key == kOptionCurrentAbName;

  @override
  Future<String> mainHandleRelayId({required String id, dynamic hint}) =>
      pendingId?.future ?? Future.value(id);

  @override
  String peerSessionError(
      {required String id, required String peerScope, dynamic hint}) {
    checkedScope = peerScope;
    return peerScope == scope ? '' : kPeerScopeChanged;
  }

  @override
  bool isDisableAb({dynamic hint}) => false;

  @override
  bool isDisableAccount({dynamic hint}) => false;

  @override
  bool isDisableGroupPanel({dynamic hint}) => false;

  @override
  Future<String> mainGetApiServer({dynamic hint}) {
    final next = nextServer;
    nextServer = null;
    return next?.future ?? Future.value(api);
  }

  @override
  Future<bool> mainSaveAb({required String json, dynamic hint}) async {
    if (!saveCache) return false;
    cache = json;
    return true;
  }

  @override
  Future<bool> mainForgetPassword(
      {required String id, required String peerScope, dynamic hint}) async {
    forgetCalls++;
    if (!canForget || peerScope != scope) return false;
    localHash = '';
    syncTag = '';
    return true;
  }

  @override
  Future<String> mainLoadRecentPeersForAb(
      {required String filter, dynamic hint}) async {
    return jsonEncode([
      {
        'id': '123',
        if (syncTag.isNotEmpty) 'hash': localHash,
        if (syncTag.isNotEmpty) 'password_sync_tag': syncTag,
      }
    ]);
  }

  @override
  Future<void> mainLoadRecentPeers({dynamic hint}) async {}

  @override
  Future<void> mainLoadFavPeers({dynamic hint}) async {}

  @override
  Future<String> mainLoadAb({dynamic hint}) async => cache;

  @override
  Future<String> mainGetMyId({dynamic hint}) async => '789';

  @override
  Future<String> mainGetUuid({dynamic hint}) async => 'test-device';

  @override
  Future<void> mainSetLocalOption(
      {required String key, required String value, dynamic hint}) async {
    if (key == 'access_token') token = value;
    if (key == 'account-logout' && token == value) {
      token = '';
      scope = '2:server';
      await mainClearAb();
      await mainClearGroup();
    }
  }

  @override
  Future<void> mainClearAb({dynamic hint}) async {
    cache = '';
    cleared.add('ab');
  }

  @override
  Future<void> mainClearGroup({dynamic hint}) async {
    cleared.add('group');
  }

  @override
  Future<String> mainLoadGroup({dynamic hint}) async => jsonEncode({
        'access_token': token,
        'account_scope': account,
        'peers': [
          {'id': '456', 'hostname': 'group-only'}
        ],
      });

  @override
  Future<List<String>> mainGetFav({dynamic hint}) async => ['123'];

  @override
  Future<bool> mainStoreFav(
      {required List<String> favs, required String peerScope, dynamic hint}) async {
    writes.add('$peerScope:$favs');
    return true;
  }

  @override
  Stream<String> mainHttpRequest(
      {required String url,
      required String method,
      String? body,
      required String header,
      dynamic hint}) async* {
    final uri = Uri.parse(url);
    final path = uri.path;
    if (path == '/api/currentUser') {
      yield jsonEncode({
        'body': '{}',
        'headers': {},
        'status_code': currentUserStatus,
      });
      return;
    }
    if (path == '/api/ab' && legacyContinue != null) {
      legacyStarted!.complete();
      await legacyContinue!.future;
    }
    if (path == deniedPath || path == '/api/ab') {
      yield jsonEncode({
        'body': 'null',
        'headers': {},
        'status_code': path == deniedPath ? 401 : 200,
      });
      return;
    }
    final key = uri.queryParameters['ab'];
    final profiles = [
      if (splitPages)
        for (var i = 0; i < 99; i++)
          {'guid': 'extra-$i', 'name': 'Book $i', 'owner': 'Jo', 'rule': 2},
      {'guid': 'a', 'name': firstName, 'owner': 'Ben', 'rule': 2},
      {'guid': 'b', 'name': secondName, 'owner': 'Jo', 'rule': 2},
      {'guid': 'c', 'name': 'My address book', 'owner': 'Jo', 'rule': 1},
      {'guid': 'd', 'name': 'Legacy address book', 'owner': 'Jo', 'rule': 2},
      {'guid': personal, 'name': 'Unexpected duplicate', 'owner': 'x'}
    ];
    final secondPage = uri.queryParameters['current'] == '2';
    final Object data = switch (path) {
      '/api/ab/personal' => {'guid': personal},
      '/api/ab/shared/profiles' => {
          'total': profiles.length + (truncated ? 1 : 0),
          'data': profiles.skip(secondPage ? 100 : 0).take(100).toList(),
        },
      '/api/ab/peers' => {
          'total': peerCount,
          'data': [
            for (var i = secondPage ? 100 : 0; i < peerCount && i < (secondPage ? 200 : 100); i++)
              {'id': (123 + i).toString(), 'alias': key, 'hash': key == personal ? localHash : '',
                'forceAlwaysRelay': (key == 'b').toString()}
          ]
        },
      _ => path.startsWith('/api/ab/tags/')
          ? [
              for (final tag in tags[uri.pathSegments.last] ?? <String>[])
                {'name': tag, 'color': 0xFF000000}
            ]
          : {},
    };
    if (method == 'delete' || method == 'put') writes.add('$path:$body');
    if (method == 'put' && pendingWrite != null) {
      final pending = pendingWrite!;
      pendingWrite = null;
      writeStarted?.complete();
      await pending.future;
    }
    yield jsonEncode({
      'body': method == 'post' ? jsonEncode(data) : '',
      'headers': {},
      'status_code': (path == '/api/ab/shared/profiles' && secondPage && secondPageFails) ||
              (path == '/api/ab/peers' && failedPeerPage == (secondPage ? 2 : 1)) ||
              (path.startsWith('/api/ab/tags/') && failTags)
          ? 503
          : 200
    });
  }
}

void main() {
  final binding = _Binding();
  Future<void> refresh() =>
      gFFI.abModel.pullAb(force: ForcePullAb.listAndCurrent, quiet: true);

  setUpAll(() async {
    isTest = true;
    platformFFI.setBindingForTesting(binding);
    await initGlobalFFI();
  });

  setUp(() async {
    await gFFI.abModel.reset(clearDisk: false);
    binding
      ..token = 'first'
      ..scope = '1:server'
      ..api = 'https://example.com'
      ..personal = 'mine'
      ..preference = ''
      ..firstName = 'Team'
      ..secondName = 'Team'
      ..fixed = false
      ..truncated = false
      ..splitPages = false
      ..secondPageFails = false
      ..peerCount = 1
      ..failedPeerPage = 0
      ..failTags = false
      ..currentUserStatus = 200
      ..deniedPath = null
      ..legacyStarted = null
      ..legacyContinue = null
      ..saveCache = true
      ..canForget = true
      ..localHash = 'previous'
      ..syncTag = 'original-tag'
      ..forgetCalls = 0
      ..pendingWrite = null
      ..writeStarted = null
      ..checkedScope = null
      ..pendingId = null
      ..nextServer = null;
    binding.writes.clear();
    binding.tags.clear();
    binding.cleared.clear();
    gFFI.userModel.userName.value = 'user';
    gFFI.peerTabModel.setCurrentTab(PeerTabIndex.ab.index);
  });

  testWidgets('long tags fit the panel while short tags share a row',
      (tester) async {
    final model = gFFI.abModel;
    final label = '标签QA' * 16;
    model.addressbooks[model.currentKey] = DummyAb()
      ..tags.addAll([label, 'A', 'B']);

    Future<void> showPanel(double width, {bool portrait = false}) async {
      await tester.pumpWidget(MaterialApp(
        home: Scaffold(
          body: Column(children: [
            SizedBox(
              width: width,
              height: portrait ? null : 240,
              child: AddressBookTagGrid(isPortrait: portrait),
            ),
          ]),
        ),
      ));
      await tester.pumpAndSettle();
    }

    final text = find.text(label);
    final tag = find.ancestor(of: text, matching: find.byType(AddressBookTag));
    final gestures =
        find.descendant(of: tag, matching: find.byType(GestureDetector));
    await showPanel(300);
    expect(tester.getSize(tag).width, 300);
    await showPanel(150);
    expect(tester.getSize(tag).width, 150);
    expect(tester.getTopLeft(find.text('A')).dy,
        tester.getTopLeft(find.text('B')).dy);
    expect(tester.widget<Text>(text).maxLines, 1);
    expect(tester.widget<Text>(text).overflow, TextOverflow.ellipsis);
    expect(tester.widget<Tooltip>(find.byTooltip(label)).triggerMode,
        TooltipTriggerMode.longPress);
    expect(tester.widget<GestureDetector>(gestures).onSecondaryTap, isNull);
    await tester.tap(text);
    await tester.pump();
    expect(model.selectedTags, [label]);

    model.addressbooks[model.currentKey] = LegacyAb()..tags.add(label);
    await showPanel(360, portrait: true);
    expect(tester.getSize(tag).width, 360);
    expect(tester.widget<Tooltip>(find.byTooltip(label)).triggerMode,
        TooltipTriggerMode.manual);
    expect(tester.widget<GestureDetector>(gestures).onLongPress, isNotNull);
    expect(tester.widget<GestureDetector>(gestures).onSecondaryTap, isNotNull);
  });

  test('a failed local forget leaves the personal book untouched', () async {
    await refresh();
    binding.canForget = false;
    final model = gFFI.abModel;
    expect(await model.forgetPassword('123', binding.scope), isFalse);
    expect(binding.writes, isEmpty);
    expect(model.hasPersonalPassword('123'), isTrue);
    expect(binding.localHash, 'previous');
  });

  test('forget follows in-flight sync and rejects a late login event', () async {
    await refresh();
    final model = gFFI.abModel;
    final pending = Completer<void>();
    final started = Completer<void>();
    binding.pendingWrite = pending;
    binding.writeStarted = started;
    final syncing = model.syncRememberedPassword('123', 'original-tag');
    await started.future;
    final clearing = model.forgetPassword('123', binding.scope);
    expect(binding.forgetCalls, 0);
    pending.complete();
    expect(await syncing, isTrue);
    expect(await clearing, isTrue);
    expect(await model.syncRememberedPassword('123', 'original-tag'), isFalse);
    expect(binding.writes, hasLength(2));
    expect(binding.writes.last, contains('"hash":""'));
    expect(model.hasPersonalPassword('123'), isFalse);
    expect(binding.cache, isNot(contains('previous')));
    binding.localHash = 'new';
    binding.syncTag = 'new-tag';
    expect(await model.syncRememberedPassword('123', 'original-tag'), isFalse);
    expect(await model.syncRememberedPassword('123', 'new-tag'), isTrue);
    expect(binding.writes.last, contains('"hash":"new"'));
  });

  test('a queued login cannot write another account on the same server', () async {
    await refresh();
    binding
      ..token = 'second'
      ..personal = 'another'
      ..syncTag = '';
    await refresh();
    final model = gFFI.abModel;
    expect(await model.syncRememberedPassword('123', 'original-tag'), isFalse);
    binding.syncTag = 'second-tag';
    expect(await model.syncRememberedPassword('123', 'original-tag'), isFalse);
    expect(binding.writes, isEmpty);
    expect(await model.syncRememberedPassword('123', 'second-tag'), isTrue);
    expect(binding.writes.single, contains('/api/ab/peer/update/another:'));
    expect(binding.writes.single, isNot(contains('second-tag')));
  });

  test('read-write books can assign existing tags but cannot manage them', () async {
    binding.tags['a'] = ['team'];
    await refresh();
    final model = gFFI.abModel;
    await model.setCurrentBook('a');
    expect(await model.addTags(['new']), isFalse);
    expect(await model.renameTag('team', 'new'), isFalse);
    expect(await model.setTagColor('team', Colors.red), isFalse);
    expect(await model.deleteTag('team'), isFalse);
    expect(binding.writes, isEmpty);
    expect(await model.changeTagForPeers(['123'], ['team']), isTrue);
    expect(binding.writes.single, contains('"tags":["team"]'));
  });

  test('tag validation counts Unicode code points before any write', () async {
    await refresh();
    final model = gFFI.abModel;
    final name = '🖥' * 64;
    expect(validateAbTag(name), isNull);
    expect(validateAbTag('${name}x'), contains('64'));
    expect(await model.addTags(['ok', '${name}x']), isFalse);
    expect(await model.renameTag('old', '${name}x'), isFalse);
    expect(binding.writes, isEmpty);
  });

  test('a cancelled rename keeps filters and refresh prunes missing tags', () async {
    binding.tags['mine'] = ['old'];
    await refresh();
    final model = gFFI.abModel;
    model.selectedTags.addAll(['old', kUntagged]);
    final delayed = Completer<String>();
    binding.nextServer = delayed;
    final rename = model.renameTag('old', 'changed');
    gFFI.peerTabModel.resetPeerView();
    delayed.complete(binding.api);
    expect(await rename, isFalse);
    expect(model.selectedTags, ['old', kUntagged]);
    binding.tags['mine'] = [];
    await refresh();
    expect(model.selectedTags, [kUntagged]);
  });

  test('rename and delete update only the original book filters', () async {
    binding.tags['mine'] = ['old'];
    binding.tags['a'] = ['old'];
    await refresh();
    final model = gFFI.abModel;
    final personal = model.current;
    personal.selectedTags.addAll(['old', kUntagged]);
    final pending = Completer<void>();
    final started = Completer<void>();
    binding.pendingWrite = pending;
    binding.writeStarted = started;
    final rename = model.renameTag('old', 'changed');
    await started.future;
    await model.setCurrentBook('a');
    model.selectedTags.add('old');
    binding.tags['mine'] = ['changed'];
    pending.complete();
    expect(await rename, isTrue);
    expect(model.selectedTags, ['old']);
    expect(personal.tags, ['changed']);
    expect(personal.selectedTags, ['changed', kUntagged]);
    await model.setCurrentBook('mine');
    binding.tags['mine'] = [];
    expect(await model.deleteTag('changed'), isTrue);
    expect(model.selectedTags, [kUntagged]);
  });

  test('a stale scope cannot clear another server and cache failure is retryable', () async {
    await refresh();
    final model = gFFI.abModel;
    expect(await model.forgetPassword('123', '0:old'), isFalse);
    expect(binding.forgetCalls, 0);
    binding.saveCache = false;
    expect(await model.forgetPassword('123', binding.scope), isFalse);
    expect(model.hasPersonalPassword('123'), isTrue);
    binding.saveCache = true;
    expect(await model.forgetPassword('123', binding.scope), isTrue);
    expect(model.hasPersonalPassword('123'), isFalse);
  });

  test('duplicate names and reserved labels never change the book role', () async {
    binding.preference = 'Team';
    await refresh();
    final model = gFFI.abModel;
    expect(model.addressbooks.keys, ['mine', 'a', 'b', 'c', 'd']);
    expect(model.currentKey, 'mine');
    expect(binding.preference, 'Team');
    expect(model.translatedName('a'), 'Team (Ben)');
    expect(model.translatedName('b'), 'Team (Jo)');
    expect(model.addressbooks['c']!.isPersonal(), isFalse);
    expect(model.addressbooks['c']!.canWrite(), isFalse);
    expect(model.addressbooks['d']!.isLegacy(), isFalse);
    await model.setCurrentBook('c');
    expect(await model.deletePeers(['123']), isFalse);
    final entries = jsonDecode(binding.cache)['ab_entries'] as List;
    expect(entries.map((entry) => entry['personal']), [true, false]);
    expect(entries.map((entry) => entry['guid']), ['mine', 'c']);
  });

  test('old names migrate safely and selected GUID survives a rename', () async {
    final model = gFFI.abModel;
    binding.preference = 'Legacy address book';
    await refresh();
    expect(model.currentKey, 'd');
    await model.setCurrentBook('b');
    expect(model.currentAbPeers.single.alias, 'b');
    binding.secondName = 'Renamed';
    await model.reset(clearDisk: false);
    await refresh();
    expect(model.currentKey, 'b');
    expect(model.translatedName('b'), 'Renamed');
    binding.personal = 'another';
    binding.token = 'second';
    await refresh();
    expect(model.currentKey, 'another');
    binding.personal = 'mine';
    binding.api = 'https://other.example.com';
    await refresh();
    expect(model.currentKey, 'mine');
  });

  test('a legacy choice follows its original GUID when another book takes its name',
      () async {
    binding.preference = 'Solo';
    binding.secondName = 'Solo';
    await refresh();
    expect(gFFI.abModel.currentKey, 'b');
    expect(binding.preference, startsWith('guid:'));
    await gFFI.abModel.reset(clearDisk: false);
    binding.firstName = 'Solo';
    binding.secondName = 'Renamed';
    await refresh();
    expect(gFFI.abModel.currentKey, 'b');
  });

  test('fixed options and incomplete profile lists do not migrate', () async {
    binding.preference = 'Solo';
    binding.secondName = 'Solo';
    binding.fixed = true;
    await refresh();
    await gFFI.abModel.setCurrentBook('a');
    expect(gFFI.abModel.currentKey, 'b');
    expect(binding.preference, 'Solo');
    await gFFI.abModel.reset(clearDisk: false);
    binding.fixed = false;
    binding.truncated = true;
    await refresh();
    expect(gFFI.abModel.currentKey, 'mine');
    expect(binding.preference, 'Solo');
    binding.truncated = false;
    await refresh();
    expect(gFFI.abModel.currentKey, 'b');
    expect(binding.preference, startsWith('guid:'));
  });

  for (final count in [99, 100, 101]) {
    test('failed pages and tags preserve the previous snapshot for $count peers', () async {
      binding.tags['mine'] = ['old'];
      await refresh();
      final model = gFFI.abModel;
      final cache = binding.cache;
      binding.peerCount = count;
      binding.tags['mine'] = ['new'];
      for (final page in [1, if (count > 100) 2, 0]) {
        binding.failedPeerPage = page;
        binding.failTags = page == 0;
        await refresh();
        expect(model.current.initialized, isFalse);
        expect(model.current.peers.single.id, '123');
        expect(model.current.tags, ['old']);
        expect(binding.cache, cache);
      }
      binding.failTags = false;
      await refresh();
      expect(model.current.initialized, isTrue);
      expect(model.current.peers, hasLength(count));
      expect(model.current.tags, ['new']);
    });
  }

  test('a failed second page cannot make a shared name unique', () async {
    binding
      ..preference = 'Team'
      ..splitPages = true
      ..secondPageFails = true;
    final model = gFFI.abModel;
    await refresh();
    expect(model.addressbooks.containsKey('a'), isFalse);
    expect(model.addressbooks.containsKey('b'), isFalse);
    expect(model.currentKey, 'mine');
    binding.secondPageFails = false;
    await refresh();
    expect(model.addressbooks.containsKey('b'), isTrue);
    expect(model.currentKey, 'mine');
    expect(binding.preference, 'Team');
  });

  test('recovery respects a manual choice and rechecks a fixed name', () async {
    binding
      ..preference = 'Other'
      ..secondName = 'Other'
      ..splitPages = true;
    final model = gFFI.abModel;
    await refresh();
    await model.setCurrentBook('a');
    binding.secondPageFails = true;
    await refresh();
    expect(model.addressbooks.containsKey('b'), isTrue);
    expect(model.currentKey, 'a');
    binding.secondPageFails = false;
    await refresh();
    expect(model.currentKey, 'a');
    await model.reset(clearDisk: false);
    binding
      ..preference = 'Team'
      ..fixed = true
      ..secondPageFails = true;
    await refresh();
    expect(model.currentKey, 'mine');
    binding.secondPageFails = false;
    await refresh();
    expect(model.currentKey, 'a');
    expect(binding.preference, 'Team');
    binding.secondName = 'Team';
    await refresh();
    expect(model.currentKey, 'mine');
  });

  test('same ID ignores delayed queries and replies after switching servers',
      () async {
    final loader = AllPeersLoader(queryOnlineDebounce: Duration.zero);
    loader.init((update) => update());
    addTearDown(loader.clear);
    final peer = Peer.fromJson({'id': '123'});
    final event = {'onlines': '123', 'offlines': ''};
    binding.onlineScopes.clear();
    loader.queryOnlines([peer]);
    binding.scope = '2:other';
    await Future<void>.delayed(Duration.zero);
    expect(binding.onlineScopes, isEmpty);
    loader.updateOnlineStateForTesting({...event, 'peer_scope': '1:server'});
    expect(peer.online, isFalse);

    loader.clear();
    binding.scope = '3:server';
    loader.init((update) => update());
    loader.queryOnlines([peer]);
    await Future<void>.delayed(Duration.zero);
    expect(binding.onlineScopes, ['3:server']);
    for (final scope in [null, '', '1:server', '2:other']) {
      final old = {...event, if (scope != null) 'peer_scope': scope};
      expect(onlineEventMatches(old), isFalse);
      loader.updateOnlineStateForTesting(old);
      expect(peer.online, isFalse);
    }
    final current = {...event, 'peer_scope': '3:server'};
    expect(onlineEventMatches(current), isTrue);
    loader.updateOnlineStateForTesting(current);
    expect(peer.online, isTrue);
  });

  test('logout invalidates autocomplete copies and pending online queries',
      () async {
    final queries = <List<String>>[];
    final loader = AllPeersLoader(
      queryOnlines: (ids) async => queries.add(ids),
      queryOnlineDebounce: Duration.zero,
    );
    var invalidated = false;
    loader.init((update) => update(), onInvalidate: () => invalidated = true);
    addTearDown(loader.clear);
    await refresh();
    await gFFI.groupModel.loadCache();
    expect(loader.peers.map((p) => p.id), containsAll(['123', '456']));
    final previous = gFFI.recentPeersModel.peers;
    gFFI.recentPeersModel.peers = [Peer.fromJson({'id': '789'})];
    addTearDown(() {
      gFFI.recentPeersModel.peers = previous;
    });
    final generation = loader.generation;
    loader.queryOnlines(loader.peers);
    binding.token = '';
    await gFFI.userModel.clearLocalModels(clearDisk: false);
    await Future<void>.delayed(Duration.zero);
    expect(loader.generation, greaterThan(generation));
    expect(invalidated, isTrue);
    expect(loader.peers, isEmpty);
    expect(queries, isEmpty);
  });

  test('a same-server logout also clears recent, favorite and group views', () async {
    await refresh();
    gFFI.recentPeersModel.peers = [Peer.fromJson({'id': '123'})];
    gFFI.favoritePeersModel.peers = [Peer.fromJson({'id': '456'})];
    gFFI.groupModel.searchAccessibleItemNameText.value = 'private';
    await gFFI.userModel.reset();
    binding
      ..token = 'second'
      ..scope = '3:acct-other';
    gFFI.userModel.onPeerContextChanged();
    expect(gFFI.abModel.addressbooks, isEmpty);
    expect(gFFI.recentPeersModel.peers, isEmpty);
    expect(gFFI.favoritePeersModel.peers, isEmpty);
    expect(gFFI.groupModel.searchAccessibleItemNameText.value, isEmpty);
    await binding.mainSetLocalOption(key: 'account-logout', value: 'first');
    expect(binding.token, 'second');
  });

  for (final path in ['/api/ab/peers', '/api/ab/tags/mine', '/api/ab']) {
    test('quiet 401 invalidates only the active owner for $path', () async {
      await refresh();
      binding.deniedPath = path;
      final book = path == '/api/ab' ? LegacyAb() : gFFI.abModel.addressbooks['mine']!;
      expect(await book.pullAbImpl(quiet: true), isFalse);
      expect(binding.token, isEmpty);
      expect(gFFI.userModel.isLogin, isFalse);
    });
  }

  for (final denied in [false, true]) {
    test('a late legacy reply cannot clear another session (denied=$denied)', () async {
      binding.legacyStarted = Completer<void>();
      binding.legacyContinue = Completer<void>();
      if (denied) binding.deniedPath = '/api/ab';
      final book = LegacyAb()..tags.add('kept');
      final pulling = book.pullAbImpl(quiet: true);
      await binding.legacyStarted!.future;
      binding
        ..token = 'second'
        ..scope = '2:server';
      binding.legacyContinue!.complete();
      expect(await pulling, isFalse);
      expect(book.tags, ['kept']);
      expect(binding.token, 'second');
    });
  }

  for (final status in [400, 401, 403]) {
    test('currentUser $status clears account lists and both caches', () async {
      await refresh();
      expect(gFFI.abModel.addressbooks, isNotEmpty);
      gFFI.groupModel.peers.add(Peer.fromJson({'id': '456'}));
      binding.currentUserStatus = status;
      await gFFI.userModel.refreshCurrentUser();
      expect(binding.token, isEmpty);
      expect(gFFI.userModel.isLogin, isFalse);
      expect(gFFI.abModel.addressbooks, isEmpty);
      expect(gFFI.groupModel.peers, isEmpty);
      expect(binding.cleared, unorderedEquals(['ab', 'group']));
    });
  }

  test('mobile connection keeps the server across asynchronous /r resolution',
      () async {
    final original = isMobile;
    addTearDown(() => isMobile = original);
    isMobile = true;
    final pending = Completer<String>();
    binding.pendingId = pending;
    final connecting = connect(_Context(), '123/r');
    binding.scope = '2:other';
    pending.complete('123');
    await connecting;
    expect(binding.checkedScope, '1:server');
    await connect(_Context(), '123', requestedPeerScope: '0:earlier');
    expect(binding.checkedScope, '0:earlier');
  });

  test('book switch retires delayed filters, selection and pending delete', () async {
    await refresh();
    final model = gFFI.abModel;
    final tabs = gFFI.peerTabModel;
    await model.setCurrentBook('a');
    final peer = model.currentAbPeers.single;
    tabs.setCurrentTabCachedPeers([peer]);
    await Future<void>.delayed(Duration.zero);
    tabs.setMultiSelectionMode(true);
    tabs.select(peer);
    final selection = tabs.selection;
    expect(selection.active, isTrue);
    tabs.setCurrentTabCachedPeers([peer]);
    final pending = Completer<String>();
    binding.nextServer = pending;
    final deleting = model.deletePeers(selection.ids);
    await model.setCurrentBook('b');
    pending.complete(binding.api);
    expect(await deleting, isFalse);
    await Future<void>.delayed(Duration.zero);
    expect(selection.active, isFalse);
    expect(tabs.selectedPeers, isEmpty);
    expect(tabs.currentTabCachedPeers, isEmpty);
    expect(tabs.multiSelectionMode, isFalse);
    expect(binding.writes, isEmpty);
    await model.setCurrentBook('a');
    expect(selection.active, isFalse);
    expect(await model.deletePeers(['123']), isTrue);
    expect(binding.writes, ['/api/ab/peer/a:["123"]']);
  });

  test('startup confirmation and same-name login replace stale views', () {
    final tabs = gFFI.peerTabModel;
    binding.scope = '';
    final startup = tabs.view;
    expect(startup.active, isFalse);
    binding.scope = '1:server';
    tabs.refreshPeerContext();
    final signedIn = tabs.view;
    expect(signedIn.active, isTrue);
    expect(startup.active, isFalse);
    binding.token = 'renewed';
    tabs.refreshPeerContext();
    expect(signedIn.active, isFalse);
    expect(tabs.view.active, isTrue);
  });

  test('old favorite and selection actions cannot follow a server or login', () async {
    final tabs = gFFI.peerTabModel;
    tabs.setCurrentTab(PeerTabIndex.recent.index);
    tabs.setCurrentTabCachedPeers([Peer.fromJson({'id': '123'})]);
    await Future<void>.delayed(Duration.zero);
    tabs.setMultiSelectionMode(true);
    tabs.selectAll();
    final selected = tabs.selection;
    final pending = selected.action.updateFavorites(selected.ids, add: false);
    binding.scope = '2:other';
    expect(await pending, isFalse);
    expect(selected.active, isFalse);
    tabs.resetPeerView();
    final action = tabs.view;
    binding.token = 'second';
    expect(await action.updateFavorites(['123'], add: true), isFalse);
    expect(binding.writes, isEmpty);
    tabs.resetPeerView();
    expect(await tabs.view.updateFavorites(['456'], add: true), isTrue);
    expect(binding.writes, ['2:other:[123, 456]']);
  });

  test('relay preset survives the cache and applies only to book launches', () async {
    await refresh();
    final model = gFFI.abModel;
    await model.setCurrentBook('b');
    final data = jsonDecode(binding.cache);
    final entries = data['ab_entries'] as List;
    final peer = Peer.fromJson(entries.last['peers'].single);
    expect(addressBookRelayFor(PeerTabIndex.ab, peer), isTrue);
    expect(addressBookRelayFor(PeerTabIndex.recent, peer), isFalse);
    expect(addressBookRelayFor(PeerTabIndex.ab, Peer.fromJson({'id': '123'})),
        isFalse);
    // An older cache has no explicit role. Use its GUID to restore the choice.
    for (final entry in entries) {
      entry.remove('personal');
    }
    binding.cache = jsonEncode(data);
    await model.reset(clearDisk: false);
    await model.loadCache();
    expect(model.personalKey, 'mine');
    expect(model.currentKey, 'b');
    expect(model.currentAbPeers.single.forceAlwaysRelay, isTrue);
  });
}
