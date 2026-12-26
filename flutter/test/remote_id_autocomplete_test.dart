import 'package:flutter/material.dart';
import 'package:idesk/common.dart';
import 'package:idesk/common/widgets/peers_view.dart';
import 'package:idesk/consts.dart';
import 'package:idesk/desktop/pages/connection_page.dart';
import 'package:idesk/generated_bridge.dart';
import 'package:idesk/models/peer_model.dart';
import 'package:idesk/models/platform_model.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:provider/provider.dart';

class _OutgoingClient extends Fake implements IDeskImpl {
  @override
  bool isOutgoingOnly({dynamic hint}) => true;
  @override
  bool isDisableAb({dynamic hint}) => true;
  @override
  bool isDisableGroupPanel({dynamic hint}) => true;
  @override
  bool mainIsOptionFixed({required String key, dynamic hint}) => false;
  String scope = '1:a';
  @override
  String mainGetLocalOption({required String key, dynamic hint}) =>
      key == 'peer-scope' ? scope : '';
  @override
  String getLocalFlutterOption({required String k, dynamic hint}) =>
      k == kOptionPeerTabVisible ? '[false,false,false,false,false]' : '';
  @override
  Future<void> setLocalFlutterOption(
      {required String k, required String v, dynamic hint}) async {}
  @override
  String translate(
          {required String name, required String locale, dynamic hint}) =>
      '';
  @override
  Future<String> mainGetLastRemoteId({dynamic hint}) async =>
      scope == '2:b' ? 'server-b' : '';
  @override
  Future<void> mainLoadRecentPeers({dynamic hint}) async {}
  @override
  Future<void> mainLoadLanPeers({dynamic hint}) async {}
}

void main() {
  testWidgets('refreshing recent peers keeps the remote ID caret',
      (tester) async {
    isTest = true;
    final client = _OutgoingClient();
    platformFFI.setBindingForTesting(client);
    await initGlobalFFI();
    await tester.pumpWidget(MaterialApp(
      theme: MyTheme.lightTheme,
      home: ChangeNotifierProvider.value(
        value: gFFI.peerTabModel,
        child: const Scaffold(body: ConnectionPage()),
      ),
    ));
    final field = find.descendant(
        of: find.byType(RawAutocomplete<Peer>),
        matching: find.byType(TextField));
    await tester.showKeyboard(field);
    await tester.pumpAndSettle();
    await tester.enterText(field, 'lhb');
    await platformFFI.tryHandle({'name': LoadEvent.recent, 'peers': '[]'});
    await tester.pumpAndSettle();

    expect(tester.widget<TextField>(field).controller!.selection,
        const TextSelection.collapsed(offset: 3));

    client.scope = '2:b';
    gFFI.recentPeersModel.clearServerPeers();
    await tester.pumpAndSettle();
    expect(tester.widget<TextField>(field).controller!.text, 'server-b');
    client.scope = '3:c';
    gFFI.recentPeersModel.clearServerPeers();
    await tester.pumpAndSettle();
    expect(tester.widget<TextField>(field).controller!.text, isEmpty);
  }, variant: TargetPlatformVariant.only(TargetPlatform.windows));
}
