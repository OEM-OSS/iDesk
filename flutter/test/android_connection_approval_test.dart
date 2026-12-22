import 'package:flutter_test/flutter_test.dart';
import 'package:idesk/models/server_model.dart';

void main() {
  test('approval and connection cards distinguish a TCP tunnel from a desktop',
      () {
    final client =
        Client(1, false, false, false, 'Peer', '123456789', true, false, false);
    expect(client.connectionLabel, 'Share screen');
    client.portForward = 'localhost:8080';
    final tunnel = Client.fromJson(client.toJson());
    expect(tunnel.connectionLabel, 'TCP tunneling');
    expect(tunnel.portForward, 'localhost:8080');
  });
}
