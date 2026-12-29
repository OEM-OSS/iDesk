import 'dart:async';
import 'dart:convert';

import 'package:flutter/material.dart';
import 'package:idesk/common/hbbs/hbbs.dart';
import 'package:idesk/common/widgets/peers_view.dart';
import 'package:idesk/consts.dart';
import 'package:idesk/models/model.dart';
import 'package:idesk/models/peer_model.dart';
import 'package:idesk/models/peer_tab_model.dart';
import 'package:idesk/models/platform_model.dart';
import 'package:get/get.dart';
import 'package:bot_toast/bot_toast.dart';

import '../utils/http_service.dart' as http;
import '../common.dart';

final syncAbOption = 'sync-ab-with-recent-sessions';

// Native context combines the configured endpoints with a switch counter,
// so an A -> B -> A transition also retires the first request.
String get _peerContext =>
    isWeb ? 'web' : bind.mainGetLocalOption(key: 'peer-scope');

class _PeerSync {
  final _source = _peerContext;
  final _revision = gFFI.abModel._sessionRevision;
  final headers = getHttpHeaders();

  bool get active =>
      _source.isNotEmpty &&
      _source == _peerContext &&
      _revision == gFFI.abModel._sessionRevision &&
      headers['Authorization'] == getHttpHeaders()['Authorization'];
}

bool shouldSyncAb() {
  return bind.mainGetLocalOption(key: syncAbOption) == 'Y';
}

final sortAbTagsOption = 'sync-ab-tags';
bool shouldSortTags() {
  return bind.mainGetLocalOption(key: sortAbTagsOption) == 'Y';
}

final filterAbTagOption = 'filter-ab-by-intersection';
bool filterAbTagByIntersection() {
  return bind.mainGetLocalOption(key: filterAbTagOption) == 'Y';
}

const _personalAddressBookName = "My address book";
const _legacyAddressBookName = "Legacy address book";
const _legacyKey = '@legacy';

const kUntagged = "Untagged";
const kMaxAbTagLength = 64;

String? validateAbTag(String tag) {
  if (tag.isEmpty) return translate('Can not be empty');
  if (tag == kUntagged || tag == translate(kUntagged)) {
    return translate('Already exists');
  }
  // Match the API's Unicode code-point limit, including non-BMP names.
  if (tag.runes.length > kMaxAbTagLength) {
    return translate('length %min% to %max%')
        .replaceAll('%min%', '1')
        .replaceAll('%max%', '$kMaxAbTagLength');
  }
  return null;
}

enum ForcePullAb {
  listAndCurrent,
  current,
}

class AbModel {
  final addressbooks = Map<String, BaseAb>.fromEntries([]).obs;
  // GUIDs belong to one authenticated API session. Names may collide or change.
  final RxString _currentKey = ''.obs;
  // A temporary fallback to the personal book is not a user selection.
  String? _manualBookKey;
  String get currentKey => _currentKey.value;
  String get personalKey {
    for (final entry in addressbooks.entries) {
      if (entry.value.isPersonal()) return entry.key;
    }
    return '';
  }

  final _dummyAb = DummyAb();
  BaseAb get current => addressbooks[currentKey] ?? _dummyAb;

  RxList<Peer> get currentAbPeers => current.peers;
  RxList<String> get currentAbTags => current.tags;
  RxList<String> get selectedTags => current.selectedTags;

  RxBool get currentAbLoading => current.abLoading;
  bool get currentAbEmpty => current.peers.isEmpty && current.tags.isEmpty;
  final _listPullError = ''.obs;
  RxString get abPullError =>
      _listPullError.value.isNotEmpty ? _listPullError : current.pullError;
  RxString get currentAbPushError => current.pushError;
  ({String api, String token})? _owner;
  ({String api, String token}) get _session =>
      (api: accountScope, token: bind.mainGetLocalOption(key: 'access_token'));
  bool get ownsSession => _owner != null && _owner == _session;
  RxBool legacyMode = false.obs;

  // Only handles peers add/remove
  final Map<String, VoidCallback> _peerIdUpdateListeners = {};

  final sortTags = shouldSortTags().obs;
  final filterByIntersection = filterAbTagByIntersection().obs;

  var _syncAllFromRecent = true;
  var _syncFromRecentLock = false;
  Future<void> _credentialWrites = Future.value();
  Future<bool> _cacheWrite = Future.value(true);
  final _pendingForget = <String, _PeerSync>{};
  var _timerCounter = 0;
  var _cacheLoadOnceFlag = false;
  int _sessionRevision = 0;
  int get sessionRevision => _sessionRevision;
  Future<void> _preferenceWrite = Future.value();
  var _pulledOnce = false;
  var listInitialized = false;
  var _maxPeerOneAb = 0;

  late final Peers peersModel;

  WeakReference<FFI> parent;

  AbModel(this.parent) {
    addressbooks.clear();
    peersModel = Peers(
        name: PeersModelName.addressBook,
        getInitPeers: () => currentAbPeers,
        loadEvent: LoadEvent.addressBook);
    if (desktopType == DesktopType.main) {
      Timer.periodic(Duration(milliseconds: 500), (timer) async {
        if (_timerCounter++ % 6 == 0) {
          if (!gFFI.userModel.isLogin) return;
          if (!listInitialized) return;
          if (!current.initialized || !current.canWrite()) return;
          _syncFromRecent();
        }
      });
    }
  }

  Future<void> reset({bool clearDisk = true}) async {
    print("reset ab model");
    _sessionRevision++;
    _cacheLoadOnceFlag = false;
    _pendingForget.clear();
    reloadRecentPeers();
    _pulling = false;
    _owner = null;
    _maxPeerOneAb = 0;
    legacyMode.value = false;
    addressbooks.clear();
    _currentKey.value = '';
    _manualBookKey = null;
    parent.target?.peerTabModel.resetPeerView();
    peersModel.clearServerPeers();
    _listPullError.value = '';
    _pulledOnce = false;
    listInitialized = false;
    _callbackPeerUpdate();
    if (clearDisk) {
      _cacheWrite = _cacheWrite.then<bool>((_) async {
        await bind.mainClearAb();
        return true;
      }).catchError((Object _) => false);
      await _cacheWrite;
    }
  }

  void clearPullErrors() {
    _listPullError.value = '';
    current.pullError.value = '';
  }

// #region ab
  /// Pulls the address book data from the server.
  ///
  /// If `force` is `ForcePullAb.listAndCurrent`, the function will pull the list of address books, current address book, and try initialize personal address book.
  /// If `force` is `ForcePullAb.current`, the function will only pull the current address book.
  /// If `quiet` is true, the function will not display any notifications or errors.
  var _pulling = false;
  Future<void> pullAb(
      {required ForcePullAb? force, required bool quiet}) async {
    if (bind.isDisableAb()) return;
    if (!gFFI.userModel.isLogin) return;
    if (gFFI.userModel.networkError.isNotEmpty) return;
    final session = _session;
    if (session.token.isEmpty) return;
    if (_owner != null && _owner != session) {
      reset(clearDisk: false);
    }
    _owner = session;
    if (_pulling) return;
    if (force == null && _pulledOnce) {
      return;
    }
    _pulling = true;
    final revision = _sessionRevision;
    if (!quiet) {
      _listPullError.value = '';
      current.pullError.value = '';
    }
    try {
      await _pullAb(force: force, quiet: quiet, revision: revision);
      if (revision == _sessionRevision && ownsSession) _refreshTab();
    } catch (_) {}
    if (revision != _sessionRevision) return;
    _pulling = false;
    _pulledOnce = ownsSession && listInitialized && current.initialized;
  }

  Future<void> _pullAb(
      {required ForcePullAb? force, required bool quiet, required int revision}) async {
    if (force == null && listInitialized && current.initialized) return;
    debugPrint("pullAb, force: $force, quiet: $quiet");
    if (!listInitialized || force == ForcePullAb.listAndCurrent) {
      try {
        final guid = await _getPersonalAbGuid(quiet: quiet);
        if (guid == null || revision != _sessionRevision || !ownsSession) return;
        if (guid.isNotEmpty && _maxPeerOneAb == 0) {
          await _getAbSettings(quiet: quiet);
          if (revision != _sessionRevision || !ownsSession) return;
        }
        final books = <String, BaseAb>{};
        var profilesComplete = false;
        if (guid.isNotEmpty) {
          final profiles = {
            guid: AbProfile(guid, _personalAddressBookName,
                gFFI.userModel.userName.value, null, ShareRule.read.value)
          };
          final shared = <String, AbProfile>{};
          profilesComplete = await _getSharedAbProfiles(shared, quiet: quiet);
          if (revision != _sessionRevision || !ownsSession) return;
          if (profilesComplete) {
            for (final p in shared.values) {
              if (p.guid != guid) profiles[p.guid] = p;
            }
          } else if (addressbooks.isNotEmpty) {
            // Preserve the complete list (including cached books) on a failed page.
            return;
          }
          for (final p in profiles.values) {
            final personal = p.guid == guid;
            final existing = addressbooks[p.guid];
            if (existing is Ab && existing.personal == personal) {
              existing.setSharedProfile(p);
              books[p.guid] = existing;
            } else {
              books[p.guid] = Ab(p, personal);
            }
          }
        } else {
          final existing = addressbooks[_legacyKey];
          books[_legacyKey] = existing is LegacyAb ? existing : LegacyAb();
        }
        final previous = current;
        if (guid != personalKey ||
            (profilesComplete && !books.containsKey(_manualBookKey)) ||
            isOptionFixed(kOptionCurrentAbName)) {
          _manualBookKey = null;
        }
        addressbooks.value = books;
        legacyMode.value = guid.isEmpty;
        final manual = _manualBookKey;
        final next = manual == null
            ? _lastBookKey(profilesComplete: profilesComplete)
            : (books.containsKey(manual) ? manual : personalKey);
        // A cold start may show the personal book alone while shared pages retry.
        listInitialized = guid.isEmpty || profilesComplete;
        _selectBook(next, previous);
        // pull current address book
        await current.pullAb(quiet: quiet);
        if (revision != _sessionRevision || !ownsSession) return;
        // try initialize personal address book
        if (!current.isPersonal()) {
          final personalAb = addressbooks[personalKey];
          if (personalAb != null && !personalAb.initialized) {
            await personalAb.pullAb(quiet: quiet);
          }
        }
      } catch (e) {
        if (revision != _sessionRevision || !ownsSession) return;
        debugPrint("pull ab list error: $e");
        _setListPullError(e, quiet: quiet);
      }
    } else if (listInitialized &&
        (!current.initialized || force == ForcePullAb.current)) {
      try {
        await current.pullAb(quiet: quiet);
      } catch (e) {
        debugPrint("pull current Ab error: $e");
      }
    }
    if (revision != _sessionRevision || !ownsSession) return;
    _callbackPeerUpdate();
    if (listInitialized && current.initialized) {
      await _saveCache();
    }
  }

  void _setListPullError(Object err, {required bool quiet, int? statusCode}) {
    if (!quiet) {
      _listPullError.value =
          '${translate('pull_ab_failed_tip')}: ${translate(err.toString())}';
    }
    if (statusCode == 401) {
      gFFI.userModel.reset(resetOther: true);
    }
  }

  Future<bool> _getAbSettings({required bool quiet}) async {
    int? statusCode;
    try {
      final api = "${await bind.mainGetApiServer()}/api/ab/settings";
      var headers = getHttpHeaders();
      headers['Content-Type'] = "application/json";
      _setEmptyBody(headers);
      final resp = await http.post(Uri.parse(api), headers: headers);
      statusCode = resp.statusCode;
      if (statusCode == 404) {
        debugPrint("HTTP 404, api server doesn't support shared address book");
        return false;
      }
      Map<String, dynamic> json =
          _jsonDecodeRespMap(decode_http_response(resp), resp.statusCode);
      if (json.containsKey('error')) {
        throw json['error'];
      }
      if (statusCode != 200) {
        throw 'HTTP $statusCode';
      }
      _maxPeerOneAb = json['max_peer_one_ab'] ?? 0;
      return true;
    } catch (err) {
      debugPrint('get ab settings err: ${err.toString()}');
      _setListPullError(err, quiet: quiet, statusCode: statusCode);
    }
    return false;
  }

  /// Loads `/api/ab/personal`.
  /// Empty means legacy API. Null means a failed lookup.
  Future<String?> _getPersonalAbGuid({required bool quiet}) async {
    int? statusCode;
    try {
      final api = "${await bind.mainGetApiServer()}/api/ab/personal";
      var headers = getHttpHeaders();
      headers['Content-Type'] = "application/json";
      _setEmptyBody(headers);
      final resp = await http.post(Uri.parse(api), headers: headers);
      statusCode = resp.statusCode;
      if (statusCode == 404) {
        debugPrint("HTTP 404, current api server is legacy mode");
        return '';
      }
      Map<String, dynamic> json =
          _jsonDecodeRespMap(decode_http_response(resp), resp.statusCode);
      if (json.containsKey('error')) {
        throw json['error'];
      }
      if (statusCode != 200) {
        throw 'HTTP $statusCode';
      }
      final guid = json['guid'];
      if (guid is! String || guid.isEmpty) throw 'Missing address book GUID';
      return guid;
    } catch (err) {
      debugPrint('get personal ab err: ${err.toString()}');
      _setListPullError(err, quiet: quiet, statusCode: statusCode);
    }
    return null;
  }

  Future<bool> _getSharedAbProfiles(Map<String, AbProfile> profiles,
      {required bool quiet}) async {
    final api = "${await bind.mainGetApiServer()}/api/ab/shared/profiles";
    int? statusCode;
    try {
      var uri0 = Uri.parse(api);
      final pageSize = 100;
      var total = 0;
      int current = 0;
      do {
        current += 1;
        var uri = Uri(
            scheme: uri0.scheme,
            host: uri0.host,
            path: uri0.path,
            port: uri0.port,
            queryParameters: {
              'current': current.toString(),
              'pageSize': pageSize.toString(),
            });
        var headers = getHttpHeaders();
        headers['Content-Type'] = "application/json";
        _setEmptyBody(headers);
        final resp = await http.post(uri, headers: headers);
        statusCode = resp.statusCode;
        if (statusCode == 404) {
          debugPrint(
              "HTTP 404, api server doesn't support shared address book");
          return current == 1 && !addressbooks.values.any((book) => !book.isPersonal());
        }
        Map<String, dynamic> json =
            _jsonDecodeRespMap(decode_http_response(resp), resp.statusCode);
        if (json.containsKey('error')) {
          throw json['error'];
        }
        if (statusCode != 200) {
          throw 'HTTP $statusCode';
        }
        final count = json['total'];
        final data = json['data'];
        if (count is! int || count < 0 || data is! List ||
            (current > 1 && count != total)) return false;
        total = count;
        for (final profile in data) {
          final u = AbProfile.fromJson(profile);
          if (u.guid.isEmpty || profiles.containsKey(u.guid)) return false;
          profiles[u.guid] = u;
        }
        if (profiles.length != (current * pageSize).clamp(0, total)) return false;
      } while (current * pageSize < total);
      return true;
    } catch (err) {
      debugPrint('_getSharedAbProfiles err: ${err.toString()}');
      _setListPullError(err, quiet: quiet, statusCode: statusCode);
    }
    return false;
  }

// #endregion

// #region rule
  List<String> addressBooksCanWrite() {
    List<String> list = [];
    addressbooks.forEach((key, value) {
      if (value.canAttach()) {
        list.add(key);
      }
    });
    return list;
  }

// #endregion

// #region peer
  Future<String?> addIdToCurrent(String id, String alias, String password,
      List<dynamic> tags, String note) async {
    if (!current.canAttach() ||
        (password.isNotEmpty && !current.canManageCredential())) {
      return translate('Permission denied');
    }
    if (currentAbPeers.where((element) => element.id == id).isNotEmpty) {
      return "$id already exists in address book ${current.name()}";
    }
    Map<String, dynamic> peer = {
      'id': id,
      'alias': alias,
      'tags': tags,
    };
    // avoid set existing password to empty
    if (password.isNotEmpty) {
      peer['password'] = password;
    }
    if (note.isNotEmpty) {
      peer['note'] = note;
    }
    final ret = await addPeersTo([peer], currentKey);
    _syncAllFromRecent = true;
    return ret;
  }

  // Use Map<String, dynamic> rather than Peer to distinguish between empty and null
  Future<String?> addPeersTo(
    List<Map<String, dynamic>> ps,
    String key,
  ) async {
    final sync = _PeerSync();
    final ab = addressbooks[key];
    if (ab == null || !ab.canAttach() || !ownsSession || !sync.active) {
      return translate('Failed');
    }
    for (var p in ps) {
      ab.removeNonExistentTags(p);
    }
    String? errMsg = await ab.addPeers(ps);
    if (!sync.active || !identical(ab, addressbooks[key])) return translate('Failed');
    if (!ab.isLegacy()) await ab.pullAb(quiet: true);
    if (!sync.active) return translate('Failed');
    if (identical(ab, current)) {
      _refreshTab();
    }
    _syncAllFromRecent = true;
    _saveCache();
    return errMsg;
  }

  Future<bool> changeTagForPeers(List<String> ids, List<dynamic> tags) async {
    final book = current;
    final sync = _PeerSync();
    if (!ownsSession || !sync.active || !book.canWrite() || ids.isEmpty) return false;
    final ret = await book.changeTagForPeers(ids, tags);
    if (!sync.active || !identical(book, current)) return false;
    await pullNonLegacyAfterChange();
    if (!sync.active || !identical(book, current)) return false;
    currentAbPeers.refresh();
    _saveCache();
    return ret;
  }

  Future<bool> changeAlias({required String id, required String alias}) async {
    bool res = await current.changeAlias(id: id, alias: alias);
    await pullNonLegacyAfterChange();
    currentAbPeers.refresh();
    _saveCache();
    return res;
  }

  Future<bool> changeNote({required String id, required String note}) async {
    bool res = await current.changeNote(id: id, note: note);
    await pullNonLegacyAfterChange();
    currentAbPeers.refresh();
    // no need to save cache
    return res;
  }

  // The timer, successful-login notification and Forget button all write
  // the same personal entry. Include reading local credentials in the queue.
  Future<bool> _serializeCredentials(Future<bool> Function() action) {
    final sync = _PeerSync();
    final result = _credentialWrites.then<bool>((_) async {
      if (!sync.active) return false;
      final ok = await action();
      return ok && sync.active;
    }).catchError((Object _) => false);
    _credentialWrites = result.then<void>((_) {});
    return result;
  }

  bool hasPersonalPassword(String id) =>
      _pendingForget[id]?.active == true ||
      (ownsSession && (addressbooks[personalKey]?.peers
          .any((p) => p.id == id && p.hash.isNotEmpty) ?? false));

  Future<bool> forgetPassword(String id, String peerScope) {
    final sync = _PeerSync();
    return _serializeCredentials(() async {
      if (!sync.active || peerScope != _peerContext) return false;
      // Never clear the server first. A failed disk write would leave a
      // non-empty local hash eligible for the next sync, even on restart.
      if (!await bind.mainForgetPassword(id: id, peerScope: peerScope)) {
        return false;
      }
      if (!sync.active) return false;
      if (_session.token.isEmpty || bind.isDisableAb()) return true;
      _pendingForget[id] = sync;
      if (addressbooks[personalKey] == null) {
        await pullAb(force: ForcePullAb.listAndCurrent, quiet: true);
      }
      if (!sync.active) return false;
      return _savePersonalHash(id, '', sync);
    });
  }

  Future<bool> syncRememberedPassword(String id, String tag) {
    final sync = _PeerSync();
    return _serializeCredentials(() async {
      if (tag.isEmpty || !sync.active || !ownsSession) return false;
      // Rust returns a hash only for the current login. Match the originating
      // event too, even if another account has since remembered the same ID.
      final raw = await bind.mainLoadRecentPeersForAb(filter: jsonEncode([id]));
      if (!sync.active || raw.isEmpty) return false;
      for (final peer in jsonDecode(raw) as List) {
        if (peer['id'] == id && peer['password_sync_tag'] == tag) {
          final hash = peer['hash'];
          if (hash is String && hash.isNotEmpty) {
            return _savePersonalHash(id, hash, sync);
          }
        }
      }
      return false;
    });
  }

  Future<bool> _savePersonalHash(String id, String hash, _PeerSync sync) async {
    final book = addressbooks[personalKey];
    if (!sync.active || !ownsSession || book == null || !book.isPersonal()) {
      return false;
    }
    if (!book.initialized && !book.peers.any((p) => p.id == id)) {
      await book.pullAb(quiet: true);
      if (!book.initialized || !sync.active || !ownsSession ||
          !identical(book, addressbooks[personalKey])) return false;
    }
    final ok = await book.changePersonalHashPassword(id, hash);
    if (!ok || !sync.active || !ownsSession ||
        !identical(book, addressbooks[personalKey])) return false;
    book._hashRevision++;
    for (final peer in book.peers.where((p) => p.id == id)) {
      peer.hash = hash;
    }
    book.peers.refresh();
    final saved = await _saveCache();
    if (saved && sync.active) _pendingForget.remove(id);
    return saved;
  }

  Future<bool> changeSharedPassword(
      String key, String id, String password) async {
    final ab = addressbooks[key];
    final sync = _PeerSync();
    if (!ownsSession || !sync.active || ab == null ||
        !ab.canManageCredential()) return false;
    final ret = await ab.changeSharedPassword(id, password);
    if (!ret || !sync.active || !identical(ab, addressbooks[key])) return false;
    await ab.pullAb(quiet: true);
    return sync.active && identical(ab, addressbooks[key]);
  }

  Future<bool> deletePeers(List<String> ids) async {
    final book = current;
    final sync = _PeerSync();
    if (!ownsSession || !sync.active || !book.canWrite() || ids.isEmpty) return false;
    if (!book.canRemove(ids)) return false;
    final ret = await book.deletePeers(ids);
    if (!sync.active || !identical(book, current)) return false;
    await pullNonLegacyAfterChange();
    if (!sync.active || !identical(book, current)) return false;
    currentAbPeers.refresh();
    _refreshTab();
    _saveCache();
    if (legacyMode.value && current.isPersonal()) {
      // non-legacy mode not add peers automatically
      Future.delayed(Duration(seconds: 2), () async {
        if (!shouldSyncAb() || !sync.active || !identical(book, current)) return;
        var hasSynced = false;
        for (var id in ids) {
          if (await bind.mainPeerExists(id: id)) {
            hasSynced = true;
            break;
          }
        }
        if (hasSynced) {
          BotToast.showText(
              contentColor: Colors.lightBlue,
              text: translate('synced_peer_readded_tip'));
          _syncAllFromRecent = true;
        }
      });
    }
    _callbackPeerUpdate();
    return ret;
  }

// #endregion

// #region tags
  Future<bool> _editTags(Future<bool> Function(BaseAb book) edit,
      {void Function(BaseAb book)? onSuccess, bool batch = false}) async {
    final key = currentKey;
    final book = current;
    final sync = _PeerSync();
    bool ownsBook() =>
        sync.active && ownsSession && identical(book, addressbooks[key]);
    if (!ownsBook() || !book.fullControl()) return false;
    final restore = book is LegacyAb ? book._snapshotTags() : null;
    final ok = await edit(book);
    if (!ownsBook()) return false;
    if (ok) {
      book._tagRevision++;
      onSuccess?.call(book);
    } else {
      restore?.call();
      // A multi-tag request can succeed for only part of the batch.
      if (!batch || book.isLegacy()) return false;
    }
    if (!book.isLegacy()) await book.pullAb(quiet: true);
    if (!ownsBook()) return false;
    _saveCache();
    return ok;
  }

  Future<bool> addTags(List<String> tagList) async {
    final tags = tagList.map((t) => t.trim()).toSet().toList();
    if (tags.isEmpty || tags.any((t) => validateAbTag(t) != null)) return false;
    return _editTags((book) => book.addTags(tags, {}), batch: tags.length > 1);
  }

  Future<bool> renameTag(String oldTag, String newTag) async {
    final name = newTag.trim();
    if (oldTag == kUntagged || validateAbTag(name) != null) return false;
    return _editTags((book) => book.renameTag(oldTag, name), onSuccess: (book) {
      final index = book.selectedTags.indexOf(oldTag);
      if (index >= 0) book.selectedTags[index] = name;
    });
  }

  Future<bool> setTagColor(String tag, Color color) async {
    if (tag == kUntagged) return false;
    return _editTags((book) => book.setTagColor(tag, color));
  }

  Future<bool> deleteTag(String tag) async {
    if (tag == kUntagged) return false;
    return _editTags((book) => book.deleteTag(tag),
        onSuccess: (book) => book.selectedTags.remove(tag));
  }

// #endregion

// #region sync from recent
  void reloadRecentPeers() {
    _syncAllFromRecent = true;
  }

  Future<void> _syncFromRecent({bool push = true}) async {
    if (_syncFromRecentLock || !shouldSyncAb()) return;
    _syncFromRecentLock = true;
    try {
      await _serializeCredentials(() async {
        await _syncFromRecentWithoutLock(push: push);
        return true;
      });
    } finally {
      _syncFromRecentLock = false;
    }
  }

  Future<void> _syncFromRecentWithoutLock({bool push = true}) async {
    Future<List<Peer>> getRecentPeers() async {
      try {
        List<String> filteredPeerIDs;
        if (_syncAllFromRecent) {
          _syncAllFromRecent = false;
          filteredPeerIDs = [];
        } else {
          final new_stored_str = await bind.mainGetNewStoredPeers();
          if (new_stored_str.isEmpty) return [];
          filteredPeerIDs = (jsonDecode(new_stored_str) as List<dynamic>)
              .map((e) => e.toString())
              .toList();
          if (filteredPeerIDs.isEmpty) return [];
        }
        final loadStr = await bind.mainLoadRecentPeersForAb(
            filter: jsonEncode(filteredPeerIDs));
        if (loadStr.isEmpty) {
          return [];
        }
        List<dynamic> mapPeers = jsonDecode(loadStr);
        List<Peer> recents = List.empty(growable: true);
        for (var m in mapPeers) {
          if (m is Map<String, dynamic>) {
            final tag = m['password_sync_tag'];
            if (tag is! String || tag.isEmpty) m.remove('hash');
            recents.add(Peer.fromJson(m));
          }
        }
        return recents;
      } catch (_) {
        debugPrint('Could not read recent peers for address book sync');
      }
      return [];
    }

    try {
      if (!shouldSyncAb() || !ownsSession) return;
      final sync = _PeerSync();
      final book = current;
      if (!sync.active) return;
      final recents = await getRecentPeers();
      if (recents.isEmpty || !sync.active || !identical(book, current)) return;
      debugPrint("sync from recent, len: ${recents.length}");
      if (current.canWrite() && current.initialized) {
        await current.syncFromRecent(recents);
      }
    } catch (e) {
      debugPrint('_syncFromRecentWithoutLock: $e');
    }
  }

  void setShouldAsync(bool v) async {
    await bind.mainSetLocalOption(
        key: syncAbOption, value: v ? 'Y' : defaultOptionNo);
    _syncAllFromRecent = true;
    _timerCounter = 0;
  }

// #endregion

// #region cache
  Future<bool> _saveCache() {
    final revision = _sessionRevision;
    _cacheWrite = _cacheWrite.then<bool>((_) async {
      final token = bind.mainGetLocalOption(key: 'access_token');
      if (revision != _sessionRevision || !ownsSession || token.isEmpty) return false;
      var ab_entries = _serializeCache();
      Map<String, dynamic> m = <String, dynamic>{
        "access_token": token,
        "account_scope": accountScope,
        "ab_entries": ab_entries,
      };
      return bind.mainSaveAb(json: jsonEncode(m));
    }).catchError((Object _) => false);
    return _cacheWrite;
  }

  List<dynamic> _serializeCache() {
    var res = [];
    addressbooks.forEach((key, value) {
      if (!value.isPersonal() && key != currentKey) return;
      res.add({
        "guid": value.sharedProfile()?.guid ?? '',
        "name": value.name(),
        "personal": value.isPersonal(),
        "tags": value.tags,
        "peers": value.peers
            .map((e) => e.toCustomJson(includingHash: value.isPersonal()))
            .toList(),
        "tag_colors": jsonEncode(value.tagColors)
      });
    });
    return res;
  }

  String _lastBookKey({bool profilesComplete = false}) {
    final saved = bind.getLocalFlutterOption(k: kOptionCurrentAbName);
    final personal = personalKey;
    if (saved.startsWith('guid:')) {
      try {
        final data = jsonDecode(saved.substring(5));
        if (data is List && data.length == 3) {
          return data[0] == accountScope && data[1] == personal &&
                  addressbooks.containsKey(data[2])
              ? data[2] as String
              : personal;
        }
      } on FormatException {
        // A pre-GUID name can start with "guid:" too.
      }
    }
    // The old preference stored the display name. Avoid guessing between
    // multiple books. A fixed deployment option may still supply a name.
    if (!profilesComplete || saved.isEmpty || saved == _personalAddressBookName) {
      return personal;
    }
    final matches = addressbooks.entries.where((e) => e.value.name() == saved);
    if (matches.length != 1) return personal;
    final key = matches.first.key;
    _rememberBook(key, replacing: saved);
    return key;
  }

  // Serialize migration and manual selection so an old write cannot win
  // after a newer choice. Cached or partial lists cannot prove uniqueness.
  void _rememberBook(String key, {String? replacing}) {
    final revision = _sessionRevision;
    final personal = personalKey;
    final identity = jsonEncode([_owner?.api, personal, key]);
    _preferenceWrite = _preferenceWrite.then((_) async {
      if (revision != _sessionRevision ||
          !ownsSession ||
          key != currentKey ||
          personal != personalKey ||
          isOptionFixed(kOptionCurrentAbName)) return;
      if (replacing != null &&
          bind.getLocalFlutterOption(k: kOptionCurrentAbName) != replacing) return;
      await bind.setLocalFlutterOption(k: kOptionCurrentAbName, v: 'guid:$identity');
    }).catchError((Object err) {
      debugPrint('Could not save the selected address book: $err');
    });
  }

  Future<void> loadCache() async {
    try {
      if (_cacheLoadOnceFlag || currentAbLoading.value) return;
      _cacheLoadOnceFlag = true;
      final access_token = bind.mainGetLocalOption(key: 'access_token');
      if (access_token.isEmpty) return;
      final revision = _sessionRevision;
      final cache = await bind.mainLoadAb();
      if (_pulling || listInitialized || revision != _sessionRevision) return;
      final data = jsonDecode(cache);
      if (data == null ||
          data['access_token'] != access_token ||
          access_token != bind.mainGetLocalOption(key: 'access_token') ||
          (!isWeb && data['account_scope'] != accountScope)) return;
      _deserializeCache(data);
      _owner = _session;
      legacyMode.value = addressbooks[_legacyKey] is LegacyAb;
      _selectBook(_lastBookKey(), current);
      _callbackPeerUpdate();
    } catch (e) {
      debugPrint("load ab cache: $e");
    }
  }

  _deserializeCache(dynamic data) {
    if (data == null) return;
    reset(clearDisk: false);
    final abEntries = data['ab_entries'];
    if (abEntries is List) {
      for (var i = 0; i < abEntries.length; i++) {
        var abEntry = abEntries[i];
        if (abEntry is Map<String, dynamic>) {
          final guid = abEntry['guid'] ?? '';
          final name = abEntry['name'] ?? '';
          if (name is! String || guid is! String) continue;
          final BaseAb ab;
          if (guid.isEmpty && name == _legacyAddressBookName) {
            ab = LegacyAb();
            addressbooks[_legacyKey] = ab;
          } else {
            if (guid.isEmpty) continue;
            final personal = abEntry['personal'] ?? (name == _personalAddressBookName);
            ab = Ab(AbProfile(guid, name, '', '', ShareRule.read.value),
                personal == true);
            addressbooks[guid] = ab;
          }
          if (abEntry['tags'] is List) {
            ab.tags.value =
                (abEntry['tags'] as List).map((e) => e.toString()).toList();
          }
          if (abEntry['peers'] is List) {
            for (var peer in abEntry['peers']) {
              ab.peers.add(Peer.fromBook(peer, personal: ab.isPersonal()));
            }
          }
          if (abEntry['tag_colors'] is String) {
            Map<String, dynamic> map = jsonDecode(abEntry['tag_colors']);
            ab.tagColors.value = Map<String, int>.from(map);
          }
        }
      }
    }
  }

// #endregion

// #region tools
  Peer? find(String id) {
    return currentAbPeers.firstWhereOrNull((e) => e.id == id);
  }

  bool idContainByCurrent(String id) {
    return currentAbPeers.where((element) => element.id == id).isNotEmpty;
  }

  void unsetSelectedTags() {
    selectedTags.clear();
  }

  List<dynamic> getPeerTags(String id) {
    final it = currentAbPeers.where((p0) => p0.id == id);
    if (it.isEmpty) {
      return [];
    } else {
      return it.first.tags;
    }
  }

  String getPeerNote(String id) {
    final it = currentAbPeers.where((p0) => p0.id == id);
    if (it.isEmpty) {
      return '';
    } else {
      return it.first.note;
    }
  }

  Color getCurrentAbTagColor(String tag) {
    if (tag == kUntagged) {
      return MyTheme.accent;
    }
    int? colorValue = current.tagColors[tag];
    if (colorValue != null) {
      return Color(colorValue);
    }
    return str2color2(tag, existing: current.tagColors.values.toList());
  }

  void _selectBook(String key, BaseAb previous) {
    _currentKey.value = key;
    if (identical(previous, current)) return;
    final tabs = parent.target?.peerTabModel;
    if (tabs != null && tabs.currentTab == PeerTabIndex.ab.index) {
      tabs.resetPeerView();
    }
    _syncAllFromRecent = true;
    // Detach the old peer list before waiting for the new HTTP response.
    _refreshTab();
  }

  Future<void> setCurrentBook(String key) async {
    if (!ownsSession ||
        !addressbooks.containsKey(key) ||
        isOptionFixed(kOptionCurrentAbName)) return;
    _manualBookKey = key;
    if (key == currentKey) {
      _rememberBook(key);
      return;
    }
    _selectBook(key, current);
    final book = current;
    _rememberBook(key);
    if (!book.initialized) await book.pullAb(quiet: false);
    if (!ownsSession || !identical(book, current)) return;
    _refreshTab();
    await _saveCache();
  }

  bool isCurrentAbFull(bool warn) {
    final res = current.isFull();
    if (res && warn) {
      BotToast.showText(
          contentColor: Colors.red, text: translate('exceed_max_devices'));
    }
    return res;
  }

  void _refreshTab() {
    platformFFI.tryHandle({'name': LoadEvent.addressBook});
  }

  // should not call this function in a loop call stack
  Future<void> pullNonLegacyAfterChange() async {
    if (!current.isLegacy()) await current.pullAb(quiet: true);
  }

  List<String> idExistIn(String id) {
    List<String> v = [];
    addressbooks.forEach((key, value) {
      if (value.peers.any((e) => e.id == id)) {
        v.add(translatedName(key));
      }
    });
    return v;
  }

  List<Peer> allPeers() {
    List<Peer> v = [];
    addressbooks.forEach((key, value) {
      // The generic ID field has no book identity. Team entries must start
      // from their card, even when the same ID appears in several books.
      if (value.isPersonal()) v.addAll(value.peers.map(Peer.copy));
    });
    return v;
  }

  String translatedName(String key) {
    final book = addressbooks[key];
    if (book == null) return '';
    if (book.isPersonal()) return translate(book.name());
    final name = book.name();
    final duplicates = addressbooks.values.where((other) =>
        other.name() == name || (other.isPersonal() && translate(other.name()) == name));
    if (duplicates.length == 1) return name;
    final owner = book.sharedProfile()?.owner ?? '';
    final uniqueOwner = owner.isNotEmpty &&
        duplicates.where((e) => e.sharedProfile()?.owner == owner).length == 1;
    return '$name (${uniqueOwner ? owner : key})';
  }

  void _callbackPeerUpdate() {
    for (var listener in _peerIdUpdateListeners.values) {
      listener();
    }
  }

  void addPeerUpdateListener(String key, VoidCallback listener) {
    _peerIdUpdateListeners[key] = listener;
  }

  void removePeerUpdateListener(String key) {
    _peerIdUpdateListeners.remove(key);
  }

// #endregion
}

abstract class BaseAb {
  final peers = List<Peer>.empty(growable: true).obs;
  final RxList<String> tags = <String>[].obs;
  final RxMap<String, int> tagColors = Map<String, int>.fromEntries([]).obs;
  final selectedTags = List<String>.empty(growable: true).obs;

  void _pruneTagFilters() {
    if (selectedTags.isEmpty) return;
    final available = {...tags, kUntagged};
    selectedTags.removeWhere((tag) => !available.contains(tag));
  }

  final pullError = "".obs;
  final pushError = "".obs;
  final abLoading = false
      .obs; // Indicates whether the UI should show a loading state for the address book.
  var abPulling =
      false; // Tracks whether a pull operation is currently in progress to prevent concurrent pulls. Unlike abLoading, this is not tied to UI updates.
  bool initialized = false;
  int _hashRevision = 0;
  int _tagRevision = 0;

  String name();

  bool isPersonal() => isLegacy();

  bool isLegacy() => this is LegacyAb;

  Future<void> pullAb({quiet = false}) async {
    if (abPulling) return;
    abPulling = true;
    if (!quiet) {
      abLoading.value = true;
      pullError.value = "";
    }
    initialized = false;
    debugPrint("pull ab \"${name()}\"");
    try {
      initialized = await pullAbImpl(quiet: quiet);
    } catch (e) {
      debugPrint("Error occurred while pulling address book: $e");
    } finally {
      abLoading.value = false;
      abPulling = false;
    }
  }

  Future<bool> pullAbImpl({quiet = false});

  Future<String?> addPeers(List<Map<String, dynamic>> ps);
  removeHash(Map<String, dynamic> p) {
    p.remove('hash');
  }

  removePassword(Map<String, dynamic> p) {
    p.remove('password');
  }

  removeNonExistentTags(Map<String, dynamic> p) {
    try {
      final oldTags = p.remove('tags');
      if (oldTags is List) {
        final newTags = oldTags.where((e) => tagContainBy(e)).toList();
        p['tags'] = newTags;
      }
    } catch (e) {
      print("removeNonExistentTags: $e");
    }
  }

  Future<bool> changeTagForPeers(List<String> ids, List<dynamic> tags);

  Future<bool> changeAlias({required String id, required String alias});

  Future<bool> changeNote({required String id, required String note});

  Future<bool> changePersonalHashPassword(String id, String hash);

  Future<bool> changeSharedPassword(String id, String password);

  Future<bool> deletePeers(List<String> ids);

  Future<bool> addTags(List<String> tagList, Map<String, int> tagColorMap);

  bool tagContainBy(String tag) {
    return tags.where((element) => element == tag).isNotEmpty;
  }

  Future<bool> renameTag(String oldTag, String newTag);

  Future<bool> setTagColor(String tag, Color color);

  Future<bool> deleteTag(String tag);

  bool isFull();

  void setSharedProfile(AbProfile profile);

  AbProfile? sharedProfile();

  bool canWrite();

  bool canConnect() => isPersonal() || sharedProfile()?.selector != null;
  bool canAttach() => isPersonal()
      ? canWrite() : sharedProfile()?.canAttach == true;
  bool canManageCredential() =>
      !isPersonal() && sharedProfile()?.canManageCredential == true;
  bool canRemove(Iterable<String> ids) {
    if (!canWrite()) return false;
    if (isPersonal() || canManageCredential()) return true;
    final selected = ids.toSet();
    return !peers.any((p) => p.hasOverride && selected.contains(p.id));
  }

  bool fullControl();

  Future<void> syncFromRecent(List<Peer> recents);
}

class LegacyAb extends BaseAb {
  bool get emtpy => peers.isEmpty && tags.isEmpty;
  // licensedDevices is obtained from personal ab, shared ab restrict it in server
  var licensedDevices = 0;

  LegacyAb();

  @override
  AbProfile? sharedProfile() {
    return null;
  }

  @override
  void setSharedProfile(AbProfile? profile) {}

  @override
  bool canWrite() {
    return true;
  }

  @override
  bool fullControl() {
    return true;
  }

  @override
  bool isFull() {
    return licensedDevices > 0 && peers.length >= licensedDevices;
  }

  @override
  String name() {
    return _legacyAddressBookName;
  }

  @override
  Future<bool> pullAbImpl({quiet = false}) async {
    final sync = _PeerSync();
    bool ret = false;
    final revision = _hashRevision;
    final tagRevision = _tagRevision;
    final api = "${await bind.mainGetApiServer()}/api/ab";
    int? statusCode;
    try {
      if (!sync.active) return false;
      final authHeaders = sync.headers;
      authHeaders['Content-Type'] = "application/json";
      authHeaders['Accept-Encoding'] = "gzip";
      final resp = await http.get(Uri.parse(api), headers: authHeaders);
      if (!sync.active) return false;
      statusCode = resp.statusCode;
      if (statusCode != 200) throw 'HTTP $statusCode';
      if (revision != _hashRevision || tagRevision != _tagRevision) return true;
      if (resp.body.toLowerCase() == "null") {
        // normal reply, empty ab return null
        tags.clear();
        _pruneTagFilters();
        tagColors.clear();
        peers.clear();
      } else if (resp.body.isNotEmpty) {
        Map<String, dynamic> json =
            _jsonDecodeRespMap(decode_http_response(resp), resp.statusCode);
        if (json.containsKey('error')) {
          throw json['error'];
        } else if (json.containsKey('data')) {
          try {
            licensedDevices = json['licensed_devices'];
            // ignore: empty_catches
          } catch (e) {}
          final data = jsonDecode(json['data']);
          if (data != null) {
            _deserialize(data);
            _pruneTagFilters();
          }
          ret = true;
        }
      }
    } catch (err) {
      if (sync.active && !quiet) {
        pullError.value =
            '${translate('pull_ab_failed_tip')}: ${translate(err.toString())}';
      }
    } finally {
      if (sync.active && statusCode == 401) {
        await gFFI.userModel.reset(resetOther: true);
      }
    }
    return ret;
  }

  Future<bool> pushAb(
      {bool toastIfFail = true, bool toastIfSucc = true}) async {
    debugPrint("pushAb: toastIfFail:$toastIfFail, toastIfSucc:$toastIfSucc");
    if (!gFFI.userModel.isLogin) return false;
    pushError.value = '';
    bool ret = false;
    try {
      //https: //stackoverflow.com/questions/68249333/flutter-getx-updating-item-in-children-list-is-not-reactive
      peers.refresh();
      final sync = _PeerSync();
      final api = "${await bind.mainGetApiServer()}/api/ab";
      if (!sync.active) return false;
      var authHeaders = sync.headers;
      authHeaders['Content-Type'] = "application/json";
      final body = jsonEncode({"data": jsonEncode(_serialize())});
      http.Response resp =
          await http.post(Uri.parse(api), headers: authHeaders, body: body);
      if (resp.statusCode == 200 &&
          (resp.body.isEmpty || resp.body.toLowerCase() == 'null')) {
        ret = true;
      } else {
        Map<String, dynamic> json =
            _jsonDecodeRespMap(decode_http_response(resp), resp.statusCode);
        if (json.containsKey('error')) {
          throw json['error'];
        } else if (resp.statusCode == 200) {
          ret = true;
        } else {
          throw 'HTTP ${resp.statusCode}';
        }
      }
    } catch (e) {
      pushError.value =
          '${translate('push_ab_failed_tip')}: ${translate(e.toString())}';
    }

    if (!ret && toastIfFail) {
      BotToast.showText(contentColor: Colors.red, text: pushError.value);
    }
    if (ret && toastIfSucc) {
      showToast(translate('Successful'));
    }
    return ret;
  }

// #region Peer
  @override
  Future<String?> addPeers(List<Map<String, dynamic>> ps) async {
    bool full = false;
    for (var p in ps) {
      if (!isFull()) {
        p.remove('password'); // legacy ab ignore password
        final index = peers.indexWhere((e) => e.id == p['id']);
        if (index >= 0) {
          _merge(Peer.fromJson(p), peers[index]);
          _mergePeerFromGroup(peers[index]);
        } else {
          peers.add(Peer.fromJson(p));
        }
      } else {
        full = true;
        break;
      }
    }
    if (!await pushAb()) {
      return "Failed to push to server";
    } else if (full) {
      return translate("exceed_max_devices");
    } else {
      return null;
    }
  }

  _mergePeerFromGroup(Peer p) {
    final g = gFFI.groupModel.peers.firstWhereOrNull((e) => p.id == e.id);
    if (g == null) return;
    if (p.username.isEmpty) {
      p.username = g.username;
    }
    if (p.hostname.isEmpty) {
      p.hostname = g.hostname;
    }
    if (p.platform.isEmpty) {
      p.platform = g.platform;
    }
  }

  @override
  Future<bool> changeTagForPeers(List<String> ids, List<dynamic> tags) async {
    peers.map((e) {
      if (ids.contains(e.id)) {
        e.tags = tags;
      }
    }).toList();
    return await pushAb();
  }

  @override
  Future<bool> changeAlias({required String id, required String alias}) async {
    final peer = peers.firstWhereOrNull((element) => element.id == id);
    if (peer == null) return false;
    final old = peer.alias;
    peer.alias = alias;
    final ok = await pushAb(toastIfSucc: false, toastIfFail: false);
    if (!ok) peer.alias = old;
    return ok;
  }

  @override
  Future<bool> changeNote({required String id, required String note}) async {
    // no need to implement
    return false;
  }

  @override
  Future<bool> changeSharedPassword(String id, String password) async {
    // no need to implement
    return false;
  }

  @override
  Future<void> syncFromRecent(List<Peer> recents) async {
    bool peerSyncEqual(Peer a, Peer b) {
      return a.hash == b.hash &&
          a.username == b.username &&
          a.platform == b.platform &&
          a.hostname == b.hostname &&
          a.alias == b.alias;
    }

    bool needSync = false;
    for (var i = 0; i < recents.length; i++) {
      var r = recents[i];
      var index = peers.indexWhere((e) => e.id == r.id);
      if (index < 0) {
        if (!isFull()) {
          peers.add(r);
          needSync = true;
        }
      } else {
        Peer old = Peer.copy(peers[index]);
        _merge(r, peers[index]);
        if (!peerSyncEqual(peers[index], old)) {
          needSync = true;
        }
      }
    }
    if (needSync) {
      await pushAb(toastIfSucc: false, toastIfFail: false);
      gFFI.abModel._refreshTab();
    }
    // Pull cannot be used for sync to avoid cyclic sync.
  }

  void _merge(Peer r, Peer p) {
    p.hash = r.hash.isEmpty ? p.hash : r.hash;
    p.username = r.username.isEmpty ? p.username : r.username;
    p.hostname = r.hostname.isEmpty ? p.hostname : r.hostname;
    p.platform = r.platform.isEmpty ? p.platform : r.platform;
    p.alias = p.alias.isEmpty ? r.alias : p.alias;
  }

  @override
  Future<bool> changePersonalHashPassword(String id, String hash) async {
    final peer = peers.firstWhereOrNull((element) => element.id == id);
    if (peer == null || peer.hash == hash) return true;
    final old = peer.hash;
    peer.hash = hash;
    final ok = await pushAb(toastIfSucc: false, toastIfFail: false);
    if (!ok) peer.hash = old;
    return ok;
  }

  @override
  Future<bool> deletePeers(List<String> ids) async {
    peers.removeWhere((e) => ids.contains(e.id));
    return await pushAb();
  }
// #endregion

// #region Tag
  // The legacy API pushes the whole edited book. Restore only the tag fields
  // on failure, leaving concurrent credential and online state untouched.
  VoidCallback _snapshotTags() {
    final oldTags = tags.toList();
    final oldColors = Map<String, int>.of(tagColors);
    final peerTags = [for (final peer in peers) (peer, peer.tags.toList())];
    return () {
      tags.value = oldTags;
      tagColors.value = oldColors;
      for (final (peer, previous) in peerTags) {
        peer.tags = previous;
      }
      peers.refresh();
    };
  }

  @override
  Future<bool> addTags(
      List<String> tagList, Map<String, int> tagColorMap) async {
    for (var e in tagList) {
      if (!tagContainBy(e)) {
        tags.add(e);
      }
      if (tagColors[e] == null) {
        tagColors[e] = str2color2(e, existing: tagColors.values.toList()).value;
      }
    }
    return await pushAb();
  }

  @override
  Future<bool> renameTag(String oldTag, String newTag) async {
    if (tags.contains(newTag)) {
      BotToast.showText(
          contentColor: Colors.red, text: 'Tag $newTag already exists');
      return false;
    }
    tags.value = tags.map((e) {
      if (e == oldTag) {
        return newTag;
      } else {
        return e;
      }
    }).toList();
    for (var peer in peers) {
      peer.tags = peer.tags.map((e) {
        if (e == oldTag) {
          return newTag;
        } else {
          return e;
        }
      }).toList();
    }
    int? oldColor = tagColors[oldTag];
    if (oldColor != null) {
      tagColors.remove(oldTag);
      tagColors.addAll({newTag: oldColor});
    }
    return await pushAb();
  }

  @override
  Future<bool> setTagColor(String tag, Color color) async {
    if (tags.contains(tag)) {
      tagColors[tag] = color.value;
    }
    return await pushAb();
  }

  @override
  Future<bool> deleteTag(String tag) async {
    tags.removeWhere((element) => element == tag);
    tagColors.remove(tag);
    for (var peer in peers) {
      if (peer.tags.isEmpty) {
        continue;
      }
      if (peer.tags.contains(tag)) {
        peer.tags.remove(tag);
      }
    }
    return await pushAb();
  }

// #endregion

  Map<String, dynamic> _serialize() {
    final peersJsonData =
        peers.map((e) => e.toCustomJson(includingHash: true)).toList();
    for (var e in tags) {
      if (tagColors[e] == null) {
        tagColors[e] = str2color2(e, existing: tagColors.values.toList()).value;
      }
    }
    final tagColorJsonData = jsonEncode(tagColors);
    return {
      "tags": tags,
      "peers": peersJsonData,
      "tag_colors": tagColorJsonData
    };
  }

  _deserialize(dynamic data) {
    if (data == null) return;
    final oldOnlineIDs = peers.where((e) => e.online).map((e) => e.id).toList();
    tags.clear();
    tagColors.clear();
    peers.clear();
    if (data['tags'] is List) {
      tags.value = (data['tags'] as List).map((e) => e.toString()).toList();
    }
    if (data['peers'] is List) {
      for (final peer in data['peers']) {
        peers.add(Peer.fromJson(peer));
      }
    }
    if (isFull()) {
      peers.removeRange(licensedDevices, peers.length);
    }
    // restore online
    peers
        .where((e) => oldOnlineIDs.contains(e.id))
        .map((e) => e.online = true)
        .toList();
    if (data['tag_colors'] is String) {
      Map<String, dynamic> map = jsonDecode(data['tag_colors']);
      tagColors.value = Map<String, int>.from(map);
    }
    // add color to tag
    final tagsWithoutColor =
        tags.toList().where((e) => !tagColors.containsKey(e)).toList();
    for (var t in tagsWithoutColor) {
      tagColors[t] = str2color2(t, existing: tagColors.values.toList()).value;
    }
  }
}

class Ab extends BaseAb {
  AbProfile profile;
  late final bool personal;
  bool get emtpy => peers.isEmpty && tags.isEmpty;

  Ab(this.profile, this.personal);

  @override
  bool isPersonal() => personal;

  @override
  String name() {
    if (personal) {
      return _personalAddressBookName;
    } else {
      return profile.name;
    }
  }

  @override
  AbProfile? sharedProfile() {
    return profile;
  }

  @override
  void setSharedProfile(AbProfile profile) {
    this.profile = profile;
  }

  @override
  bool isFull() {
    return gFFI.abModel._maxPeerOneAb > 0 &&
        peers.length >= gFFI.abModel._maxPeerOneAb;
  }

  @override
  bool canWrite() {
    if (personal) {
      return true;
    } else {
      return profile.canWrite;
    }
  }

  @override
  bool fullControl() {
    if (personal) {
      return true;
    } else {
      return profile.canWrite && profile.rule == ShareRule.fullControl.value;
    }
  }

  @override
  Future<bool> pullAbImpl({quiet = false}) async {
    final sync = _PeerSync();
    final tagRevision = _tagRevision;
    final revision = _hashRevision;
    final tmpPeers = <Peer>[];
    final tmpTags = <AbTag>[];
    if (!await _fetchPeers(tmpPeers, sync, quiet: quiet) || !sync.active) return false;
    if (!await _fetchTags(tmpTags, sync, quiet: quiet) || !sync.active) return false;
    // A newer local edit won the race. Never publish a mixed snapshot.
    if (tagRevision != _tagRevision || revision != _hashRevision) {
      return pullAbImpl(quiet: quiet);
    }
    peers.value = tmpPeers;
    tags.value = tmpTags.map((e) => e.name).toList();
    _pruneTagFilters();
    Map<String, int> tmpTagColors = {};
    for (var t in tmpTags) {
      tmpTagColors[t.name] = t.color;
    }
    tagColors.value = tmpTagColors;
    return true;
  }

  Future<bool> _fetchPeers(List<Peer> tmpPeers, _PeerSync sync, {quiet = false}) async {
    final api = "${await bind.mainGetApiServer()}/api/ab/peers";
    int? statusCode;
    try {
      var uri0 = Uri.parse(api);
      final pageSize = 100;
      final ids = <String>{};
      var total = 0;
      int current = 0;
      do {
        current += 1;
        var uri = Uri(
            scheme: uri0.scheme,
            host: uri0.host,
            path: uri0.path,
            port: uri0.port,
            queryParameters: {
              'current': current.toString(),
              'pageSize': pageSize.toString(),
              'ab': profile.guid,
            });
        if (!sync.active) return false;
        var headers = sync.headers;
        headers['Content-Type'] = "application/json";
        _setEmptyBody(headers);
        final resp = await http.post(uri, headers: headers);
        statusCode = resp.statusCode;
        Map<String, dynamic> json =
            _jsonDecodeRespMap(decode_http_response(resp), resp.statusCode);
        if (json.containsKey('error')) {
          throw json['error'];
        }
        if (resp.statusCode != 200) {
          throw 'HTTP ${resp.statusCode}';
        }
        final count = json['total'];
        final data = json['data'];
        if (count is! int || count < 0 || data is! List ||
            (current > 1 && count != total)) {
          throw 'Invalid address book page';
        }
        total = count;
        for (final profile in data) {
          final peer = Peer.fromBook(profile, personal: personal);
          if (peer.id.isEmpty || !ids.add(peer.id)) throw 'Invalid address book peer';
          tmpPeers.add(peer);
        }
        if (tmpPeers.length != (current * pageSize).clamp(0, total)) {
          throw 'Incomplete address book page';
        }
      } while (current * pageSize < total);
      return true;
    } catch (err) {
      if (sync.active && !quiet) {
        pullError.value =
            '${translate('pull_ab_failed_tip')}: ${translate(err.toString())}';
      }
    } finally {
      if (sync.active && statusCode == 401) {
        await gFFI.userModel.reset(resetOther: true);
      }
    }
    return false;
  }

  Future<bool> _fetchTags(List<AbTag> tmpTags, _PeerSync sync, {quiet = false}) async {
    final api = "${await bind.mainGetApiServer()}/api/ab/tags/${profile.guid}";
    int? statusCode;
    try {
      var uri0 = Uri.parse(api);
      var uri = Uri(
        scheme: uri0.scheme,
        host: uri0.host,
        path: uri0.path,
        port: uri0.port,
      );
      if (!sync.active) return false;
      var headers = sync.headers;
      headers['Content-Type'] = "application/json";
      _setEmptyBody(headers);
      final resp = await http.post(uri, headers: headers);
      statusCode = resp.statusCode;
      List<dynamic> json =
          _jsonDecodeRespList(decode_http_response(resp), resp.statusCode);
      if (resp.statusCode != 200) {
        throw 'HTTP ${resp.statusCode}';
      }

      for (final d in json) {
        final t = AbTag.fromJson(d);
        int index = tmpTags.indexWhere((e) => e.name == t.name);
        if (index < 0) {
          tmpTags.add(t);
        } else {
          tmpTags[index] = t;
        }
      }
      return true;
    } catch (err) {
      if (sync.active && !quiet) {
        pullError.value =
            '${translate('pull_ab_failed_tip')}: ${translate(err.toString())}';
      }
    } finally {
      if (sync.active && statusCode == 401) {
        await gFFI.userModel.reset(resetOther: true);
      }
    }
    return false;
  }

  bool _canSubmit(PeerAction source) =>
      source.active &&
      gFFI.abModel.ownsSession &&
      identical(gFFI.abModel.addressbooks[profile.guid], this) &&
      canWrite();

  bool _canEditTags(PeerAction source) => _canSubmit(source) && fullControl();

// #region Peers
  @override
  Future<String?> addPeers(List<Map<String, dynamic>> ps) async {
    try {
      final action = gFFI.peerTabModel.view;
      final headers = getHttpHeaders()..['Content-Type'] = "application/json";
      final api =
          "${await bind.mainGetApiServer()}/api/ab/peer/add/${profile.guid}";
      for (var p in ps) {
        if (!_canSubmit(action) || !canAttach()) return translate('Failed');
        if (peers.firstWhereOrNull((e) => e.id == p['id']) != null) {
          continue;
        }
        if (isFull()) {
          return translate("exceed_max_devices");
        }
        if (personal) {
          removePassword(p);
        } else {
          removeHash(p);
          if (p.containsKey('password')) {
            if (!canManageCredential() ||
                !await http.writeBookCredential(Uri.parse(api), headers, p, add: true)) {
              return translate('Failed');
            }
            continue;
          }
        }
        String body = jsonEncode(p);
        final resp =
            await http.post(Uri.parse(api), headers: headers, body: body);
        final errMsg = _jsonDecodeActionResp(resp);
        if (errMsg.isNotEmpty) {
          return errMsg;
        }
      }
    } catch (err) {
      return err.toString();
    }
    return null;
  }

  @override
  Future<bool> changeTagForPeers(List<String> ids, List<dynamic> tags) async {
    try {
      final action = gFFI.peerTabModel.view;
      final headers = getHttpHeaders()..['Content-Type'] = "application/json";
      final api =
          "${await bind.mainGetApiServer()}/api/ab/peer/update/${profile.guid}";
      var ret = true;
      for (var id in ids) {
        if (!_canSubmit(action)) return false;
        final body = jsonEncode({"id": id, "tags": tags});
        final resp =
            await http.put(Uri.parse(api), headers: headers, body: body);
        final errMsg = _jsonDecodeActionResp(resp);
        if (errMsg.isNotEmpty) {
          BotToast.showText(contentColor: Colors.red, text: errMsg);
          ret = false;
          break;
        }
      }
      return ret;
    } catch (err) {
      debugPrint('changeTagForPeers err: ${err.toString()}');
      return false;
    }
  }

  @override
  Future<bool> changeAlias({required String id, required String alias}) async {
    try {
      final action = gFFI.peerTabModel.view;
      final headers = getHttpHeaders()..['Content-Type'] = "application/json";
      final api =
          "${await bind.mainGetApiServer()}/api/ab/peer/update/${profile.guid}";
      if (!_canSubmit(action)) return false;
      final body = jsonEncode({"id": id, "alias": alias});
      final resp = await http.put(Uri.parse(api), headers: headers, body: body);
      final errMsg = _jsonDecodeActionResp(resp);
      if (errMsg.isNotEmpty) {
        BotToast.showText(contentColor: Colors.red, text: errMsg);
        return false;
      }
      return true;
    } catch (err) {
      debugPrint('changeAlias err: ${err.toString()}');
      return false;
    }
  }

  @override
  Future<bool> changeNote({required String id, required String note}) async {
    try {
      final action = gFFI.peerTabModel.view;
      final headers = getHttpHeaders()..['Content-Type'] = "application/json";
      final api =
          "${await bind.mainGetApiServer()}/api/ab/peer/update/${profile.guid}";
      if (!_canSubmit(action)) return false;
      final body = jsonEncode({"id": id, "note": note});
      final resp = await http.put(Uri.parse(api), headers: headers, body: body);
      final errMsg = _jsonDecodeActionResp(resp);
      if (errMsg.isNotEmpty) {
        BotToast.showText(contentColor: Colors.red, text: errMsg);
        return false;
      }
      return true;
    } catch (err) {
      debugPrint('changeNote err: ${err.toString()}');
      return false;
    }
  }

  Future<bool> _setPassword(Map<String, dynamic> bodyContent) async {
    try {
      final sync = _PeerSync();
      final api =
          "${await bind.mainGetApiServer()}/api/ab/peer/update/${profile.guid}";
      if (!sync.active) return false;
      var headers = sync.headers;
      headers['Content-Type'] = "application/json";
      if (!personal) {
        return canManageCredential() &&
            identical(gFFI.abModel.addressbooks[profile.guid], this) &&
            await http.writeBookCredential(Uri.parse(api), headers, bodyContent);
      }
      final resp = await http.put(Uri.parse(api),
          headers: headers, body: jsonEncode(bodyContent));
      return resp.statusCode == 200 && resp.body.isEmpty;
    } catch (_) {
      return false;
    }
  }

  @override
  Future<bool> changePersonalHashPassword(String id, String hash) async {
    if (!personal) return false;
    if (!peers.any((e) => e.id == id)) return true;
    return await _setPassword({"id": id, "hash": hash});
  }

  @override
  Future<bool> changeSharedPassword(String id, String password) async {
    if (!canManageCredential() || !peers.any((p) => p.id == id)) return false;
    return await _setPassword({"id": id, "password": password});
  }

  @override
  Future<void> syncFromRecent(List<Peer> recents) async {
    bool uiUpdate = false;
    bool saveCache = false;
    final sync = _PeerSync();
    final api =
        "${await bind.mainGetApiServer()}/api/ab/peer/update/${profile.guid}";
    if (!sync.active) return;
    var headers = sync.headers;
    headers['Content-Type'] = "application/json";

    Future<bool> trySyncOnePeer(Peer p, Peer r) async {
      var map = Map<String, String>.fromEntries([]);
      if (p.sameServer != true &&
          r.username.isNotEmpty &&
          p.username != r.username) {
        p.username = r.username;
        map['username'] = r.username;
      }
      if (p.sameServer != true &&
          r.hostname.isNotEmpty &&
          p.hostname != r.hostname) {
        p.hostname = r.hostname;
        map['hostname'] = r.hostname;
      }
      if (p.sameServer != true &&
          r.platform.isNotEmpty &&
          p.platform != r.platform) {
        p.platform = r.platform;
        map['platform'] = r.platform;
      }
      if (personal && r.hash.isNotEmpty && p.hash != r.hash) {
        p.hash = r.hash;
        map['hash'] = r.hash;
        saveCache = true;
      }
      if (map.isEmpty) {
        // no need to sync
        return false;
      }
      map['id'] = p.id;
      final body = jsonEncode(map);
      final resp = await http.put(Uri.parse(api), headers: headers, body: body);
      final errMsg = _jsonDecodeActionResp(resp);
      if (errMsg.isNotEmpty) {
        debugPrint('syncOnePeer errMsg: $errMsg');
        return false;
      }
      uiUpdate = true;
      return true;
    }

    try {
      // Not add new peers because IDs that are not on the server can't be synced, then sync will happen every startup.
      for (var p in peers) {
        Peer? r = recents.firstWhereOrNull((e) => e.id == p.id);
        if (r != null) {
          if (!sync.active) return;
          await trySyncOnePeer(p, r);
        }
      }
      // Pull cannot be used for sync to avoid cyclic sync.
      if (!sync.active) return;
      if (uiUpdate && identical(gFFI.abModel.current, this)) {
        peers.refresh();
      }
      if (saveCache) {
        gFFI.abModel._saveCache();
      }
    } catch (err) {
      debugPrint('syncFromRecent err: ${err.toString()}');
    }
  }

  @override
  Future<bool> deletePeers(List<String> ids) async {
    try {
      final action = gFFI.peerTabModel.view;
      final headers = getHttpHeaders()..['Content-Type'] = "application/json";
      final api =
          "${await bind.mainGetApiServer()}/api/ab/peer/${profile.guid}";
      if (!_canSubmit(action)) return false;
      final body = jsonEncode(ids);
      final resp =
          await http.delete(Uri.parse(api), headers: headers, body: body);
      final errMsg = _jsonDecodeActionResp(resp);
      if (errMsg.isNotEmpty) {
        BotToast.showText(contentColor: Colors.red, text: errMsg);
        return false;
      }
      return true;
    } catch (err) {
      debugPrint('deletePeers err: ${err.toString()}');
      return false;
    }
  }
// #endregion

// #region Tags
  @override
  Future<bool> addTags(
      List<String> tagList, Map<String, int> tagColorMap) async {
    try {
      final action = gFFI.peerTabModel.view;
      final headers = getHttpHeaders()..['Content-Type'] = "application/json";
      final api =
          "${await bind.mainGetApiServer()}/api/ab/tag/add/${profile.guid}";
      for (var t in tagList) {
        if (!_canEditTags(action)) return false;
        final body = jsonEncode({
          "name": t,
          "color": tagColorMap[t] ??
              str2color2(t, existing: tagColors.values.toList()).value,
        });
        final resp =
            await http.post(Uri.parse(api), headers: headers, body: body);
        final errMsg = _jsonDecodeActionResp(resp);
        if (errMsg.isNotEmpty) {
          BotToast.showText(contentColor: Colors.red, text: errMsg);
          return false;
        }
      }
      return true;
    } catch (err) {
      debugPrint('addTags err: ${err.toString()}');
      return false;
    }
  }

  @override
  Future<bool> renameTag(String oldTag, String newTag) async {
    if (tags.contains(newTag)) {
      BotToast.showText(
          contentColor: Colors.red, text: 'Tag $newTag already exists');
      return false;
    }
    try {
      final action = gFFI.peerTabModel.view;
      final headers = getHttpHeaders()..['Content-Type'] = "application/json";
      final api =
          "${await bind.mainGetApiServer()}/api/ab/tag/rename/${profile.guid}";
      if (!_canEditTags(action)) return false;
      final body = jsonEncode({
        "old": oldTag,
        "new": newTag,
      });
      final resp = await http.put(Uri.parse(api), headers: headers, body: body);
      final errMsg = _jsonDecodeActionResp(resp);
      if (errMsg.isNotEmpty) {
        BotToast.showText(contentColor: Colors.red, text: errMsg);
        return false;
      }
      return true;
    } catch (err) {
      debugPrint('renameTag err: ${err.toString()}');
      return false;
    }
  }

  @override
  Future<bool> setTagColor(String tag, Color color) async {
    try {
      final action = gFFI.peerTabModel.view;
      final headers = getHttpHeaders()..['Content-Type'] = "application/json";
      final api =
          "${await bind.mainGetApiServer()}/api/ab/tag/update/${profile.guid}";
      if (!_canEditTags(action)) return false;
      final body = jsonEncode({
        "name": tag,
        "color": color.value,
      });
      final resp = await http.put(Uri.parse(api), headers: headers, body: body);
      final errMsg = _jsonDecodeActionResp(resp);
      if (errMsg.isNotEmpty) {
        BotToast.showText(contentColor: Colors.red, text: errMsg);
        return false;
      }
      return true;
    } catch (err) {
      debugPrint('setTagColor err: ${err.toString()}');
      return false;
    }
  }

  @override
  Future<bool> deleteTag(String tag) async {
    try {
      final action = gFFI.peerTabModel.view;
      final headers = getHttpHeaders()..['Content-Type'] = "application/json";
      final api = "${await bind.mainGetApiServer()}/api/ab/tag/${profile.guid}";
      if (!_canEditTags(action)) return false;
      final body = jsonEncode([tag]);
      final resp =
          await http.delete(Uri.parse(api), headers: headers, body: body);
      final errMsg = _jsonDecodeActionResp(resp);
      if (errMsg.isNotEmpty) {
        BotToast.showText(contentColor: Colors.red, text: errMsg);
        return false;
      }
      return true;
    } catch (err) {
      debugPrint('deleteTag err: ${err.toString()}');
      return false;
    }
  }

// #endregion
}

// DummyAb is for current ab is null
class DummyAb extends BaseAb {
  @override
  bool isFull() {
    return false;
  }

  @override
  Future<String?> addPeers(List<Map<String, dynamic>> ps) async {
    return "dummpy";
  }

  @override
  Future<bool> addTags(
      List<String> tagList, Map<String, int> tagColorMap) async {
    return false;
  }

  @override
  bool canWrite() {
    return false;
  }

  @override
  bool fullControl() {
    return false;
  }

  @override
  Future<bool> changeAlias({required String id, required String alias}) async {
    return false;
  }

  @override
  Future<bool> changeNote({required String id, required String note}) async {
    return false;
  }

  @override
  Future<bool> changePersonalHashPassword(String id, String hash) async {
    return false;
  }

  @override
  Future<bool> changeSharedPassword(String id, String password) async {
    return false;
  }

  @override
  Future<bool> changeTagForPeers(List<String> ids, List tags) async {
    return false;
  }

  @override
  Future<bool> deletePeers(List<String> ids) async {
    return false;
  }

  @override
  Future<bool> deleteTag(String tag) async {
    return false;
  }

  @override
  String name() {
    return "dummpy";
  }

  @override
  Future<bool> pullAbImpl({quiet = false}) async {
    return false;
  }

  @override
  Future<bool> renameTag(String oldTag, String newTag) async {
    return false;
  }

  @override
  Future<bool> setTagColor(String tag, Color color) async {
    return false;
  }

  @override
  AbProfile? sharedProfile() {
    return null;
  }

  @override
  void setSharedProfile(AbProfile profile) {}

  @override
  Future<void> syncFromRecent(List<Peer> recents) async {}
}

Map<String, dynamic> _jsonDecodeRespMap(String body, int statusCode) {
  try {
    Map<String, dynamic> json = jsonDecode(body);
    return json;
  } catch (e) {
    final err = body.isNotEmpty && body.length < 128 ? body : e.toString();
    if (statusCode != 200) {
      throw 'HTTP $statusCode, $err';
    }
    throw err;
  }
}

List<dynamic> _jsonDecodeRespList(String body, int statusCode) {
  try {
    List<dynamic> json = jsonDecode(body);
    return json;
  } catch (e) {
    final err = body.isNotEmpty && body.length < 128 ? body : e.toString();
    if (statusCode != 200) {
      throw 'HTTP $statusCode, $err';
    }
    throw err;
  }
}

String _jsonDecodeActionResp(http.Response resp) {
  var errMsg = '';
  if (resp.statusCode == 200 && resp.body.isEmpty) {
    // ok
  } else {
    try {
      errMsg = jsonDecode(resp.body)['error'].toString();
    } catch (_) {}
    if (errMsg.isEmpty) {
      if (resp.statusCode != 200) {
        errMsg = 'HTTP ${resp.statusCode}';
      }
      if (resp.body.isNotEmpty) {
        if (errMsg.isNotEmpty) {
          errMsg += ', ';
        }
        errMsg += resp.body;
      }
      if (errMsg.isEmpty) {
        errMsg = "unknown error";
      }
    }
  }
  return errMsg;
}

// https://github.com/seanmonstar/reqwest/issues/838
void _setEmptyBody(Map<String, String> headers) {
  headers['Content-Length'] = '0';
}
