import 'dart:convert';
import 'package:flutter/foundation.dart';
import 'package:idesk/consts.dart';
import 'package:http/http.dart' as http;
import '../models/platform_model.dart';
import 'package:idesk/common.dart';
export 'package:http/http.dart' show Response;

enum HttpMethod { get, post, put, delete }

class HttpService {
  // A request can outlive the selected API (IPC updates, paginated pulls).
  // Check both the destination and bearer before sending or accepting data.
  void _checkAccount(Uri url, String? authorization) {
    if (isWeb || authorization == null) return;
    final scope = accountScope;
    final token = bind.mainGetLocalOption(key: 'access_token');
    if (scope.isNotEmpty && token.isNotEmpty && authorization == 'Bearer $token') {
      final api = Uri.parse('${jsonDecode(scope)[0]}/api/');
      if (url.origin == api.origin && url.path.startsWith(api.path)) {
        return;
      }
    }
    throw StateError('Account or server changed');
  }

  Future<http.Response> sendRequest(
    Uri url,
    HttpMethod method, {
    Map<String, String>? headers,
    dynamic body,
  }) async {
    headers ??= {'Content-Type': 'application/json'};

    // Use Rust HTTP implementation for non-web platforms for consistency.
    var useFlutterHttp = (isWeb || kIsWeb);
    if (!useFlutterHttp) {
      final enableFlutterHttpOnRust =
          mainGetLocalBoolOptionSync(kOptionEnableFlutterHttpOnRust);
      // Use flutter http if:
      // Not `enableFlutterHttpOnRust` and no proxy is set
      useFlutterHttp =
          !(enableFlutterHttpOnRust || await bind.mainGetProxyStatus());
    }

    final auth = headers['Authorization'];
    _checkAccount(url, auth);
    if (useFlutterHttp) {
      final response = await _pollFlutterHttp(url, method,
          headers: headers, body: body);
      _checkAccount(url, auth);
      return response;
    }

    String headersJson = jsonEncode(headers);
    String methodName = method.toString().split('.').last;
    final resJson = await bind.mainHttpRequest(
        url: url.toString(),
        method: methodName.toLowerCase(),
        body: body,
        header: headersJson).first;
    _checkAccount(url, auth);
    return _parseHttpResponse(resJson);
  }

  // The Rust branch has its own per-attempt timeouts.
  static const _requestTimeout = Duration(seconds: 30);

  Future<http.Response> _pollFlutterHttp(
    Uri url,
    HttpMethod method, {
    Map<String, String>? headers,
    dynamic body,
  }) async {
    final client = http.Client();
    try {
      var response = http.Response('', 400);

      switch (method) {
        case HttpMethod.get:
          response =
              await client.get(url, headers: headers).timeout(_requestTimeout);
          break;
        case HttpMethod.post:
          response = await client
              .post(url, headers: headers, body: body)
              .timeout(_requestTimeout);
          break;
        case HttpMethod.put:
          response = await client
              .put(url, headers: headers, body: body)
              .timeout(_requestTimeout);
          break;
        case HttpMethod.delete:
          response = await client
              .delete(url, headers: headers, body: body)
              .timeout(_requestTimeout);
          break;
        default:
          throw Exception('Unsupported HTTP method');
      }

      return response;
    } finally {
      client.close();
    }
  }

  http.Response _parseHttpResponse(String responseJson) {
    try {
      var parsedJson = jsonDecode(responseJson);
      String body = parsedJson['body'];
      Map<String, String> headers = {};
      for (var key in parsedJson['headers'].keys) {
        headers[key] = parsedJson['headers'][key];
      }
      int statusCode = parsedJson['status_code'];
      return http.Response(body, statusCode, headers: headers);
    } catch (e) {
      print('Failed to parse response\n$responseJson\nError:\n$e');
      throw Exception('Failed to parse response.\n$responseJson');
    }
  }
}

// Use the existing Rust bridge for authenticated shared writes. This path
// verifies the API, bearer and TLS and never retries through the raw proxy.
Future<bool> writeBookCredential(Uri url, Map<String, String> headers,
    Map<String, dynamic> payload, {bool add = false}) async {
  try {
    final auth = headers['Authorization'];
    if (isWeb || kIsWeb || auth == null) return false;
    final service = HttpService();
    service._checkAccount(url, auth);
    final response = await bind.mainHttpRequest(
        url: url.toString(),
        method: add ? 'book-post' : 'book-put',
        body: jsonEncode(payload),
        header: jsonEncode(headers)).first;
    service._checkAccount(url, auth);
    return response == 'book-ok';
  } catch (_) {
    return false;
  }
}

Future<http.Response> get(Uri url, {Map<String, String>? headers}) async {
  return await HttpService().sendRequest(url, HttpMethod.get, headers: headers);
}

Future<http.Response> post(Uri url,
    {Map<String, String>? headers, Object? body, Encoding? encoding}) async {
  return await HttpService()
      .sendRequest(url, HttpMethod.post, body: body, headers: headers);
}

Future<http.Response> put(Uri url,
    {Map<String, String>? headers, Object? body, Encoding? encoding}) async {
  return await HttpService()
      .sendRequest(url, HttpMethod.put, body: body, headers: headers);
}

Future<http.Response> delete(Uri url,
    {Map<String, String>? headers, Object? body, Encoding? encoding}) async {
  return await HttpService()
      .sendRequest(url, HttpMethod.delete, body: body, headers: headers);
}
