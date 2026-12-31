import 'dart:async';
import 'dart:convert';

import 'package:bot_toast/bot_toast.dart';
import 'package:flutter/material.dart';
import 'package:idesk/common/hbbs/hbbs.dart';
import 'package:idesk/models/ab_model.dart';
import 'package:get/get.dart';

import '../common.dart';
import '../utils/http_service.dart' as http;
import 'model.dart';
import 'platform_model.dart';

class UserModel {
  int _loginRevision = 0;
  String? _refreshToken;
  String? _viewContext;

  String get _context => isWeb ? 'web' : bind.mainGetLocalOption(key: 'peer-scope');

  // Native events and the login response can arrive in either order. Apply
  // each new profile exactly once and invalidate list requests synchronously.
  void onPeerContextChanged() {
    if (isWeb || _viewContext == _context) return;
    _viewContext = _context;
    parent.target?.peerTabModel.resetPeerView();
    gFFI.recentPeersModel.clearServerPeers();
    gFFI.favoritePeersModel.clearServerPeers();
    if (!gFFI.abModel.ownsSession) {
      unawaited(gFFI.abModel.reset(clearDisk: false));
    }
    if (!gFFI.groupModel.ownsSession) {
      unawaited(gFFI.groupModel.reset(clearDisk: false));
    }
    gFFI.abModel.reloadRecentPeers();
    unawaited(bind.mainLoadRecentPeers());
    unawaited(bind.mainLoadFavPeers());
  }

  final RxString userName = ''.obs;
  final RxString displayName = ''.obs;
  final RxString avatar = ''.obs;
  final RxBool isAdmin = false.obs;
  final RxString networkError = ''.obs;
  // True when networkError carries a server-reported error rather than a
  // connectivity failure; netWorkErrorWidget hides the network tip then.
  final RxBool networkErrorFromServer = false.obs;
  bool get isLogin => userName.isNotEmpty;
  String get displayNameOrUserName =>
      displayName.value.trim().isEmpty ? userName.value : displayName.value;
  String get accountLabelWithHandle {
    final username = userName.value.trim();
    if (username.isEmpty) {
      return '';
    }
    final preferred = displayName.value.trim();
    if (preferred.isEmpty || preferred == username) {
      return username;
    }
    return '$preferred (@$username)';
  }

  WeakReference<FFI> parent;

  UserModel(this.parent) {
    userName.listen((p0) {
      parent.target?.peerTabModel.resetPeerView();
      // When user name becomes empty, show login button
      // When user name becomes non-empty:
      //  For _updateLocalUserInfo, network error will be set later
      //  For login success, should clear network error
      networkError.value = '';
    });
  }

  Future<void> refreshCurrentUser() async {
    parent.target?.peerTabModel.refreshPeerContext();
    if (bind.isDisableAccount()) return;
    networkError.value = '';
    networkErrorFromServer.value = false;
    final token = bind.mainGetLocalOption(key: 'access_token');
    if (token == '') {
      if (isLogin) await clearLocalModels(clearDisk: false);
      await updateOtherModels();
      return;
    }
    onPeerContextChanged();
    _updateLocalUserInfo();
    final url = await bind.mainGetApiServer();
    final body = {
      'id': await bind.mainGetMyId(),
      'uuid': await bind.mainGetUuid()
    };
    if (_refreshToken == token || token != bind.mainGetLocalOption(key: 'access_token')) {
      return;
    }
    try {
      _refreshToken = token;
      final http.Response response;
      try {
        response = await http.post(Uri.parse('$url/api/currentUser'),
            headers: {
              'Content-Type': 'application/json',
              'Authorization': 'Bearer $token'
            },
            body: json.encode(body));
      } catch (e) {
        if (token != bind.mainGetLocalOption(key: 'access_token')) return;
        networkError.value = e.toString();
        rethrow;
      }
      if (token != bind.mainGetLocalOption(key: 'access_token')) return;
      final status = response.statusCode;
      if (status == 401 || status == 400 || status == 403) {
        // Both responses invalidate this login. Retire account data before
        // the finally block attempts to refresh the other models.
        await reset(resetOther: true);
        return;
      }
      final data = json.decode(decode_http_response(response));
      final error = data['error'];
      if (error != null) {
        // The only failure known to come from the server itself, so the
        // check-your-network tip does not apply. Flag before the message is
        // set in the catch below so rebuilds read a consistent pair.
        networkErrorFromServer.value = true;
        throw error;
      }

      final user = UserPayload.fromJson(data);
      if (!isWeb) {
        await bind.mainSetLocalOption(
            key: 'account-profile',
            value: jsonEncode([accountScope, token, jsonEncode(user)]));
      }
      if (token != bind.mainGetLocalOption(key: 'access_token')) return;
      _parseAndUpdateUser(user);
    } catch (e) {
      if (token != bind.mainGetLocalOption(key: 'access_token')) return;
      debugPrint('Failed to refresh current user');
      // Surface failures in the address book / group tabs, which offer a
      // retry. Anything not flagged above -- transport errors, non-JSON or
      // unexpected-schema bodies (e.g. a filter's block page) -- keeps the
      // check-your-network tip.
      if (networkError.value.isEmpty) {
        networkError.value = e.toString();
      }
    } finally {
      if (_refreshToken == token) _refreshToken = null;
      if (token == bind.mainGetLocalOption(key: 'access_token')) {
        await updateOtherModels();
      }
    }
  }

  static Map<String, dynamic>? getLocalUserInfo() {
    final userInfo = bind.mainGetLocalOption(key: 'user_info');
    if (userInfo == '') {
      return null;
    }
    try {
      return json.decode(userInfo);
    } catch (e) {
      debugPrint('Could not decode local account profile');
    }
    return null;
  }

  _updateLocalUserInfo() {
    final userInfo = getLocalUserInfo();
    if (userInfo != null) {
      userName.value = (userInfo['name'] ?? '').toString();
      displayName.value = (userInfo['display_name'] ?? '').toString();
      avatar.value = (userInfo['avatar'] ?? '').toString();
    }
  }

  Future<bool> reset({bool resetOther = true}) async {
    _loginRevision++;
    final token = bind.mainGetLocalOption(key: 'access_token');
    if (isWeb) {
      await bind.mainSetLocalOption(key: 'access_token', value: '');
      await bind.mainSetLocalOption(key: 'user_info', value: '');
      await bind.mainSetLocalOption(key: 'verifier', value: '');
    } else if (token.isNotEmpty) {
      await bind.mainSetLocalOption(key: 'account-logout', value: token);
      final current = bind.mainGetLocalOption(key: 'access_token');
      if (current.isNotEmpty) {
        // A new login owns its own models. A failed write retains this one.
        if (current == token) {
          networkError.value = translate('local_logout_failed');
          showToast(networkError.value, timeout: const Duration(seconds: 8));
        }
        return false;
      }
    }
    await clearLocalModels(resetOther: resetOther, clearDisk: isWeb);
    onPeerContextChanged();
    return true;
  }

  Future<void> clearLocalModels({bool resetOther = true, bool clearDisk = true}) async {
    _refreshToken = null;
    parent.target?.peerTabModel.resetPeerView();
    gFFI.recentPeersModel.clearServerPeers();
    gFFI.favoritePeersModel.clearServerPeers();
    userName.value = '';
    displayName.value = '';
    avatar.value = '';
    isAdmin.value = false;
    networkError.value = '';
    networkErrorFromServer.value = false;
    if (resetOther) {
      await Future.wait([
        gFFI.abModel.reset(clearDisk: clearDisk),
        gFFI.groupModel.reset(clearDisk: clearDisk),
      ]);
    }
  }

  void _parseAndUpdateUser(UserPayload user) {
    onPeerContextChanged();
    parent.target?.peerTabModel.refreshPeerContext();
    userName.value = user.name;
    displayName.value = user.displayName;
    avatar.value = user.avatar;
    isAdmin.value = user.isAdmin;
    if (isWeb) {
      bind.mainSetLocalOption(key: 'user_info', value: jsonEncode(user));
      // ugly here, tmp solution
      bind.mainSetLocalOption(key: 'verifier', value: user.verifier ?? '');
    }
  }

  // update ab and group status
  static Future<void> updateOtherModels() async {
    await Future.wait([
      gFFI.abModel.pullAb(force: ForcePullAb.listAndCurrent, quiet: false),
      gFFI.groupModel.pull()
    ]);
  }

  Future<bool> logOut({String? apiServer}) async {
    if (!isWeb) return reset();
    final tag = gFFI.dialogManager.showLoading(translate('Waiting'));
    final authHeaders = getHttpHeaders();
    await reset();
    try {
      final url = apiServer ?? await bind.mainGetApiServer();
      authHeaders['Content-Type'] = "application/json";
      await http
          .post(Uri.parse('$url/api/logout'),
              body: jsonEncode({
                'id': await bind.mainGetMyId(),
                'uuid': await bind.mainGetUuid(),
              }),
              headers: authHeaders)
          .timeout(Duration(seconds: 2));
    } catch (e) {
      debugPrint("Could not confirm remote logout");
    } finally {
      gFFI.dialogManager.dismissByTag(tag);
    }
    return true;
  }

  /// throw [RequestException]
  Future<LoginResponse> login(LoginRequest loginRequest, String scope) async {
    final revision = ++_loginRevision;
    final context = _context;
    final url = await bind.mainGetApiServer();
    if (!isWeb && (scope.isEmpty || scope != accountScope)) {
      throw RequestException(0, 'Invalid server configuration');
    }
    final resp = await http.post(Uri.parse('$url/api/login'),
        body: jsonEncode(loginRequest.toJson()));

    final Map<String, dynamic> body;
    try {
      body = jsonDecode(decode_http_response(resp));
    } catch (_) {
      debugPrint("Invalid login response");
      if (resp.statusCode != 200) {
        BotToast.showText(
            contentColor: Colors.red, text: 'HTTP ${resp.statusCode}');
      }
      throw RequestException(resp.statusCode, 'Invalid login response');
    }
    if (resp.statusCode != 200) {
      throw RequestException(resp.statusCode, body['error'] ?? '');
    }
    if (body['error'] != null) {
      throw RequestException(0, body['error']);
    }

    if (scope != accountScope || revision != _loginRevision || context != _context) {
      throw RequestException(0, 'Invalid server configuration');
    }
    final response = LoginResponse.fromJson(body);
    final token = response.access_token;
    if (response.type == HttpType.kAuthResTypeToken && token != null) {
      final user = jsonEncode(response.user ?? {});
      if (isWeb) {
        await bind.mainSetLocalOption(key: 'access_token', value: token);
        await bind.mainSetLocalOption(key: 'user_info', value: user);
      } else {
        await bind.mainSetLocalOption(
            key: 'account-session',
            value: jsonEncode([
              scope, token, user, context,
              if (body['device_ticket'] is String) ...[
                body['device_ticket'],
                body['device_ticket_exp'] is int ? body['device_ticket_exp'] : null,
              ],
            ]));
        if (scope != accountScope || revision != _loginRevision ||
            bind.mainGetLocalOption(key: 'access_token') != token) {
          throw RequestException(0, 'Invalid server configuration');
        }
      }
      if (response.user != null) _parseAndUpdateUser(response.user!);
    }
    return response;
  }

  LoginResponse getLoginResponseFromAuthBody(Map<String, dynamic> body) {
    final LoginResponse loginResponse;
    try {
      loginResponse = LoginResponse.fromJson(body);
    } catch (e) {
      debugPrint("login: jsonDecode LoginResponse failed: ${e.toString()}");
      rethrow;
    }

    final isLogInDone = loginResponse.type == HttpType.kAuthResTypeToken &&
        loginResponse.access_token != null;
    if (isLogInDone && !isWeb &&
        bind.mainGetLocalOption(key: 'access_token') != loginResponse.access_token) {
      throw RequestException(0, 'Invalid server configuration');
    }
    if (isLogInDone && loginResponse.user != null) {
      _loginRevision++;
      _parseAndUpdateUser(loginResponse.user!);
    }

    return loginResponse;
  }

  /// Throws on network failures, non-success responses, and invalid response
  /// data. Returns an empty list when no API server is configured or a
  /// successful response contains no third-party login options.
  static Future<List<dynamic>> queryOidcLoginOptions() async {
    final url = await bind.mainGetApiServer();
    if (url.trim().isEmpty) return [];
    final resp = await http.get(Uri.parse('$url/api/login-options'));
    const successStatusCodeStart = 200;
    const successStatusCodeEnd = 300;
    if (resp.statusCode < successStatusCodeStart ||
        resp.statusCode >= successStatusCodeEnd) {
      throw RequestException(
          resp.statusCode, resp.reasonPhrase ?? 'Request failed');
    }
    final List<String> ops = [];
    for (final item in jsonDecode(resp.body)) {
      ops.add(item as String);
    }
    for (final item in ops) {
      if (item.startsWith('common-oidc/')) {
        return jsonDecode(item.substring('common-oidc/'.length));
      }
    }
    return ops
        .where((item) => item.startsWith('oidc/'))
        .map((item) => {'name': item.substring('oidc/'.length)})
        .toList();
  }
}
