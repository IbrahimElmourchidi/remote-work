// The remote screen against a small fake computer whose connection drops.
import 'dart:convert';
import 'dart:io';
import 'dart:typed_data';

import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:remote_work/models/device.dart';
import 'package:remote_work/screens/remote_screen.dart';
import 'package:remote_work/services/agent_connection.dart';

class FakeComputer {
  FakeComputer(this._server) {
    _server.listen((req) async {
      if (req.uri.path == '/api/info') {
        req.response.write(jsonEncode({'device_id': 'pc'}));
        await req.response.close();
        return;
      }
      if (offline > 0) {
        offline--;
        req.response.statusCode = 503;
        await req.response.close();
        return;
      }
      final ws = await WebSocketTransformer.upgrade(req);
      final messages = <Map<String, dynamic>>[];
      ws.listen((data) {
        final m = jsonDecode(data as String) as Map<String, dynamic>;
        if (m['t'] != 'auth') return messages.add(m);
        if (forgotten) {
          ws.add(jsonEncode({'t': 'auth_error', 'reason': 'unknown_token'}));
          return;
        }
        sessions.add((ws, messages));
        ws.add(jsonEncode({
          't': 'auth_ok',
          'device': {'device_id': 'pc', 'name': 'Desk', 'os': 'linux'},
        }));
        ws.add(jsonEncode({
          't': 'monitors',
          'active': 0,
          'monitors': [
            for (var i = 0; i < 2; i++)
              {'index': i, 'name': 'S$i', 'width': 640, 'height': 360, 'primary': i == 0},
          ],
        }));
      });
    });
  }

  final HttpServer _server;
  final sessions = <(WebSocket, List<Map<String, dynamic>>)>[];
  int offline = 0; // refuse this many connections
  bool forgotten = false;

  Future<AgentConnection> connect() =>
      AgentConnection.auth(lanEndpoint('127.0.0.1', _server.port), deviceId: 'pc', token: 't');
}

void main() {
  LiveTestWidgetsFlutterBinding.ensureInitialized();

  testWidgets('a dropped connection comes back with the same screen and sound', (tester) async {
    HttpOverrides.global = null; // the test framework blocks the network
    final messenger = tester.binding.defaultBinaryMessenger;
    messenger.setMockMessageHandler(
      'dev.flutter.pigeon.wakelock_plus_platform_interface.WakelockPlusApi.toggle',
      (_) async => const StandardMessageCodec().encodeMessage([null]),
    );
    for (final name in ['flutter_pcm_sound/methods', 'com.llfbandit.record/messages']) {
      messenger.setMockMethodCallHandler(MethodChannel(name), (_) async => null);
    }

    Future<void> until(bool Function() ready, String what) async {
      final end = DateTime.now().add(const Duration(seconds: 12));
      while (!ready()) {
        if (DateTime.now().isAfter(end)) fail('timed out waiting for: $what');
        await tester.pump(const Duration(milliseconds: 50));
      }
    }

    final server = await HttpServer.bind(InternetAddress.loopbackIPv4, 0);
    addTearDown(() => server.close(force: true));
    final pc = FakeComputer(server);
    final first = await pc.connect();
    await tester.pumpWidget(MaterialApp(
      home: Builder(
        builder: (context) => Scaffold(
          body: TextButton(
            onPressed: () => Navigator.of(context).push(
              MaterialPageRoute<void>(builder: (_) => RemoteScreen(conn: first, reconnect: pc.connect)),
            ),
            child: const Text('Open'),
          ),
        ),
      ),
    ));
    await tester.tap(find.text('Open'));

    bool got(int session, String t) => pc.sessions[session].$2.any((m) => m['t'] == t);
    await until(() => got(0, 'desktop_audio_start'), 'sound in the first session');
    expect(pc.sessions[0].$2.firstWhere((m) => m['t'] == 'set_quality')['patches'], isTrue);
    first.selectMonitor(1);
    await until(() => got(0, 'select_monitor'), 'second screen');

    // The network drops, and the first attempt to come back fails.
    pc.offline = 1;
    await pc.sessions[0].$1.close();
    await until(() => find.text('Reconnecting…').evaluate().isNotEmpty, 'the notice');
    await until(() => pc.sessions.length == 2, 'a new session');
    await until(() => got(1, 'select_monitor'), 'the same screen as before');
    expect(pc.sessions[1].$2.firstWhere((m) => m['t'] == 'select_monitor')['index'], 1);
    expect(got(1, 'set_quality') && got(1, 'desktop_audio_start'), isTrue);
    expect(got(1, 'audio_start'), isFalse, reason: 'the microphone was off');
    await until(() => find.text('Reconnecting…').evaluate().isEmpty, 'the notice to go away');

    // Pictures work again: each one shown is acknowledged.
    final head = ByteData(19)
      ..setUint8(0, 4)
      ..setUint32(1, 9, Endian.little);
    pc.sessions[1].$1.add(head.buffer.asUint8List());
    await until(() => got(1, 'frame_ack'), 'an answer to a picture');

    // Forgotten on the computer: leave at once instead of trying for a minute.
    pc.forgotten = true;
    await pc.sessions[1].$1.close();
    await until(() => find.byType(RemoteScreen).evaluate().isEmpty, 'the screen to close');
    expect(find.textContaining('Disconnected'), findsOneWidget);
    expect(pc.sessions.length, 2);
  });
}
