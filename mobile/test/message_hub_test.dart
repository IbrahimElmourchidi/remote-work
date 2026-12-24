// Messages and questions from a small fake computer.
import 'dart:convert';
import 'dart:io';

import 'package:flutter/services.dart';
import 'package:flutter_local_notifications/flutter_local_notifications.dart';

import 'package:flutter_test/flutter_test.dart';
import 'package:remote_work/models/computer.dart';
import 'package:remote_work/models/device.dart';
import 'package:remote_work/services/device_store.dart';
import 'package:remote_work/services/discovery.dart';
import 'package:remote_work/services/message_hub.dart';
import 'package:remote_work/services/notifier.dart';
import 'package:shared_preferences/shared_preferences.dart';

class FakeComputer {
  FakeComputer(this.server) {
    server.listen((req) async {
      if (req.uri.path == '/api/info') {
        req.response.write(jsonEncode({'device_id': 'pc'}));
        await req.response.close();
        return;
      }
      if (off) {
        req.response.statusCode = 503;
        await req.response.close();
        return;
      }
      final ws = await WebSocketTransformer.upgrade(req);
      ws.listen((data) {
        final m = jsonDecode(data as String) as Map<String, dynamic>;
        got.add(m);
        if (m['t'] != 'auth') return;
        send({'t': 'auth_ok', 'device': {'device_id': 'pc', 'name': 'Desk', 'os': 'linux', 'features': ['ask']}});
        send({'t': 'open_questions', 'ids': open});
      });
      socket = ws;
    });
  }

  final HttpServer server;
  WebSocket? socket;
  final got = <Map<String, dynamic>>[];
  bool off = false;
  List<int> open = [];

  void send(Map<String, dynamic> m) => socket!.add(jsonEncode(m));
  void message(int id, String title, {Map<String, dynamic>? ask, String? tag}) => send(
      {'t': 'notification', 'id': id, 'title': title, 'body': '', 'ts': id, 'ask': ?ask, 'tag': ?tag});
}

Future<void> until(bool Function() ready, String what) async {
  final end = DateTime.now().add(const Duration(seconds: 8));
  while (!ready()) {
    if (DateTime.now().isAfter(end)) fail('timed out waiting for: $what');
    await Future<void>.delayed(const Duration(milliseconds: 10));
  }
}

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  final messenger = TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger;
  final shown = <Map<Object?, Object?>>[];
  final cancelled = <Object?>[];

  late FakeComputer pc;
  late MessageHub hub;

  setUp(() async {
    HttpOverrides.global = null;
    FlutterLocalNotificationsPlatform.instance = AndroidFlutterLocalNotificationsPlugin();
    shown.clear();
    cancelled.clear();
    messenger.setMockMethodCallHandler(const MethodChannel('dexterous.com/flutter/local_notifications'), (call) async {
      if (call.method == 'show') shown.add(call.arguments as Map<Object?, Object?>);
      if (call.method == 'cancel') cancelled.add((call.arguments as Map)['id']);
      return null;
    });
    messenger.setMockMethodCallHandler(
        const MethodChannel('plugins.it_nomads.com/flutter_secure_storage'), (_) async => null);
    SharedPreferences.setMockInitialValues({});

    final s = await HttpServer.bind(InternetAddress.loopbackIPv4, 0);
    addTearDown(() => s.close(force: true));
    pc = FakeComputer(s);
    final store = DeviceStore();
    await store.upsert(
        SavedDevice(id: 'pc', name: 'My desk', os: 'linux', host: '127.0.0.1', port: s.port, token: 't', lastUsed: 0));
    hub = MessageHub(store, LanDiscovery());
    await hub.init();
    addTearDown(hub.dispose);
    await until(() => hub.stateOf('pc') == LinkState.listening, 'the connection');
  });

  List<Map<String, dynamic>> answers() => pc.got.where((m) => m['t'] == 'answer').toList();
  List<Object?> buttons(Map<Object?, Object?> n) =>
      [for (final a in ((n['platformSpecifics']! as Map)['actions'] as List? ?? const [])) (a as Map)['title']];

  test('a question is answered, and the computer confirms it', () async {
    pc.message(5, 'Deploy?', ask: {'options': ['Yes', 'No'], 'text': false});
    await until(() => shown.isNotEmpty, 'a notification');
    expect(buttons(shown.single), ['Yes', 'No']);
    final m = hub.messages.single;
    expect((m.open, m.deviceName), (true, 'My desk'));

    hub.answer(m, 'Yes');
    expect(hub.pendingAnswer(m), 'Yes');
    await until(() => answers().isNotEmpty, 'the answer');
    expect(answers().single, {'t': 'answer', 'id': 5, 'text': 'Yes'});
    pc.send({'t': 'answered', 'id': 5, 'answer': 'Yes'});
    await until(() => !m.open, 'the confirmation');
    expect((m.ask!.answer, hub.pendingAnswer(m)), ('Yes', null));
    expect(cancelled, isNotEmpty);
    hub.answer(m, 'No');
    expect(hub.pendingAnswer(m), isNull, reason: 'it is over');
  });

  test('an answer given without a connection is sent later', () async {
    pc.message(6, 'Continue?', ask: {'options': <String>[], 'text': true});
    await until(() => hub.messages.isNotEmpty, 'the question');
    expect(buttons(shown.single), ['Answer']);
    pc.off = true;
    await pc.socket!.close();
    await until(() => hub.stateOf('pc') == LinkState.offline, 'the connection to drop');
    hub.answer(hub.messages.single, 'later');
    await Future<void>.delayed(const Duration(milliseconds: 200));
    expect(answers(), isEmpty);

    pc
      ..off = false
      ..open = [6];
    hub.retryNow();
    await until(() => answers().isNotEmpty, 'the answer after reconnecting');
    expect(answers().single['text'], 'later');
  });

  test('says so when an answer came too late', () async {
    pc.message(7, 'Now?', ask: {'options': ['Yes'], 'text': false});
    await until(() => hub.messages.isNotEmpty, 'the question');
    final m = hub.messages.single;
    pc.off = true;
    await pc.socket!.close();
    await until(() => hub.stateOf('pc') == LinkState.offline, 'the connection to drop');
    hub.answer(m, 'Yes');
    pc.off = false; // but nobody waits anymore: `open` is empty
    hub.retryNow();
    await until(() => !m.open, 'the end of the question');
    expect(m.ask!.answer, isNull);
    await until(() => shown.length == 2, 'the notice');
    expect(shown.last['title'], 'Your answer came too late');
    expect(answers(), isEmpty);
  });

  test('progress replaces itself, a message is shown once, and questions are not cleared', () async {
    pc.message(1, '10%', tag: 'build');
    pc.message(2, '50%', tag: 'build');
    pc.message(2, '50%', tag: 'build');
    pc.message(3, 'Sure?', ask: {'options': ['Yes'], 'text': false});
    await until(() => hub.messages.length == 2 && shown.length == 3, 'the messages');
    expect([for (final m in hub.messages) m.title], ['Sure?', '50%']);
    expect(shown[0]['id'], shown[1]['id'], reason: 'the same place in the list');
    hub.clearMessages();
    expect(hub.messages.single.title, 'Sure?');

    // Answered on another phone.
    pc.send({'t': 'answered', 'id': 3, 'answer': 'Yes'});
    await until(() => !hub.messages.single.open, 'the end');
    expect(shown.length, 3, reason: 'that is no news');
  });

  test('a question too long for a notification says that there is more', () {
    HubMessage message(String body, {Ask? ask}) =>
        HubMessage(deviceId: 'pc', deviceName: 'Desk', id: 1, title: 'Claude wants to run a command', body: body, ts: 0, ask: ask);
    const ask = Ask(options: ['Allow', 'Deny']);
    expect(Notifier.textOf(message('ls', ask: ask)), 'ls');
    expect(Notifier.textOf(message('x' * 600, ask: ask)), startsWith('⚠ Long.'));
    expect(Notifier.textOf(message('line\n' * 12, ask: ask)), endsWith('line\n'));
    expect(Notifier.textOf(message('line\n' * 12, ask: ask)), startsWith('⚠ Long.'));
    expect(Notifier.textOf(message('x' * 600)), 'x' * 600, reason: 'nothing to answer');
  });
}
