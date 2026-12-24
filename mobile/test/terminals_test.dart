// Terminals and file transfers against a small fake computer.
import 'dart:convert';
import 'dart:io';
import 'dart:typed_data';

import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:remote_work/models/computer.dart';
import 'package:remote_work/models/device.dart';
import 'package:remote_work/services/agent_connection.dart';
import 'package:remote_work/services/computers.dart';
import 'package:remote_work/services/device_store.dart';
import 'package:remote_work/services/discovery.dart';
import 'package:remote_work/services/terminals.dart';
import 'package:remote_work/services/transfers.dart';

class FakeComputer {
  FakeComputer(this.server) {
    server.listen((req) async {
      switch (req.uri.path) {
        case '/api/info':
          req.response.write(jsonEncode({'device_id': 'pc'}));
          await req.response.close();
        case '/ws':
          final ws = await WebSocketTransformer.upgrade(req);
          sockets.add(ws);
          ws.listen((data) => _onMessage(ws, data));
        case '/api/file':
          await _sendFile(req);
        case '/api/upload':
          await _takeFile(req);
      }
    });
  }

  static Future<FakeComputer> start() async {
    HttpOverrides.global = null;
    final s = await HttpServer.bind(InternetAddress.loopbackIPv4, 0);
    addTearDown(() => s.close(force: true));
    return FakeComputer(s);
  }

  final HttpServer server;
  final sockets = <WebSocket>[];
  final got = <Map<String, dynamic>>[];
  final typed = <(int, String)>[];

  /// Number → what it printed so far.
  final terminals = <int, String>{};
  int _next = 1;

  void _onMessage(WebSocket ws, Object? data) {
    void send(Map<String, dynamic> m) => ws.add(jsonEncode(m));
    if (data is List<int>) {
      final b = ByteData.sublistView(Uint8List.fromList(data));
      expect(b.getUint8(0), 7);
      typed.add((b.getUint32(1, Endian.little), utf8.decode(data.sublist(5))));
      return;
    }
    final m = jsonDecode(data as String) as Map<String, dynamic>;
    got.add(m);
    switch (m['t']) {
      case 'auth':
        send({'t': 'auth_ok', 'device': {'device_id': 'pc', 'name': 'Desk', 'os': 'linux', 'features': ['terminal', 'files']}});
      case 'list_terminals':
        send({'t': 'terminals', 'terminals': [for (final id in terminals.keys) {'id': id, 'title': 't$id', 'quiet': 100 - id}]});
      case 'open_terminal':
        final id = m['id'] as int? ?? _next++;
        final past = terminals.putIfAbsent(id, () => '');
        send({'t': 'terminal_opened', 'terminal': {'id': id, 'title': 't$id', 'quiet': 0}});
        if (past.isNotEmpty) print(id, '\x1bc\x1b[3J$past');
      case 'close_terminal':
        terminals.remove(m['id']);
        send({'t': 'terminal_closed', 'id': m['id']});
    }
  }

  void print(int id, String text) => printBytes(id, utf8.encode(text));
  void printBytes(int id, List<int> bytes) =>
      sockets.last.add([7, ...(ByteData(4)..setUint32(0, id, Endian.little)).buffer.asUint8List(), ...bytes]);

  // ---- files

  Uint8List file = Uint8List(0);

  /// Downloads stop after this many bytes, once.
  int? breakAfter;
  final ranges = <String?>[];
  final uploaded = <(String, String?, List<int>)>[];

  Future<void> _sendFile(HttpRequest req) async {
    expect(req.headers.value('authorization'), 'Bearer t');
    final range = req.headers.value('range');
    ranges.add(range);
    if (req.uri.queryParameters['path'] != '/data.bin') {
      req.response.statusCode = 404;
      req.response.write('There is no such file.');
      return req.response.close();
    }
    final from = range == null ? 0 : int.parse(range.substring(6, range.length - 1));
    final res = req.response
      ..statusCode = range == null ? 200 : 206
      ..contentLength = file.length - from;
    if (breakAfter case final stop?) {
      breakAfter = null;
      final socket = await res.detachSocket();
      socket.add(file.sublist(from, from + stop));
      await socket.flush();
      await Future<void>.delayed(const Duration(milliseconds: 50));
      return socket.destroy();
    }
    res.add(file.sublist(from));
    await res.close();
  }

  Future<void> _takeFile(HttpRequest req) async {
    final q = req.uri.queryParameters;
    final data = await req.fold(<int>[], (all, chunk) => all..addAll(chunk));
    uploaded.add((q['name']!, q['dir'], data));
    req.response.write(jsonEncode({'path': '/home/me/Downloads/${q['name']}', 'name': q['name'], 'size': data.length}));
    await req.response.close();
  }

  Future<AgentConnection> connect() =>
      AgentConnection.auth(lanEndpoint('127.0.0.1', server.port), deviceId: 'pc', token: 't', tools: true);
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

  String screen(TerminalTab t) => t.terminal.buffer.getText().trim();

  test('opens one when there is none, and shows what it prints', () async {
    final pc = await FakeComputer.start();
    final all = Terminals(pc.connect);
    addTearDown(all.dispose);
    await until(() => all.current != null, 'a terminal');
    expect(pc.got.firstWhere((m) => m['t'] == 'auth')['mode'], 'tools');
    // A character split between two messages.
    final arabic = utf8.encode('سلام');
    pc.printBytes(1, [...utf8.encode('hi '), ...arabic.sublist(0, 3)]);
    pc.printBytes(1, arabic.sublist(3));
    await until(() => screen(all.current!).contains('سلام'), 'the text');
    expect(screen(all.current!), 'hi سلام');

    all.current!.terminal.textInput('ls\r');
    all.takeModifiers = () => ['ctrl'];
    all.current!.terminal.textInput('c');
    await until(() => pc.typed.length == 2, 'what was typed');
    expect(pc.typed, [(1, 'ls\r'), (1, '\x03')]);

    all.current!.terminal.resize(50, 20);
    all.current!.terminal.resize(50, 12);
    await until(() => pc.got.any((m) => m['t'] == 'resize_terminal'), 'the size');
    expect(pc.got.where((m) => m['t'] == 'resize_terminal').single, {'t': 'resize_terminal', 'id': 1, 'cols': 50, 'rows': 12});
  });

  test('comes back to the same one, without answering old questions of programs', () async {
    final pc = await FakeComputer.start();
    pc.terminals[1] = 'quiet one';
    // `\x1b[6n` asks the terminal where the cursor is.
    pc.terminals[2] = 'build ok\x1b[6n';
    final all = Terminals(pc.connect);
    addTearDown(all.dispose);
    await until(() => all.current != null && screen(all.current!) == 'build ok', 'the busiest one');
    expect(all.tabs.length, 2);
    expect(all.current!.id, 2);
    expect(pc.typed, isEmpty, reason: 'that question was answered long ago');
    pc.print(2, '\x1b[6n');
    await until(() => pc.typed.isNotEmpty, 'an answer to a new question');

    final shown = all.current;
    pc.terminals[2] = 'build ok, tests ok';
    await pc.sockets.last.close();
    await until(() => pc.sockets.length == 2 && screen(all.current!) == 'build ok, tests ok', 'the same after a reconnect');
    expect(identical(all.current, shown), isTrue, reason: 'what is selected in it stays');

    all.select(all.byId(1)!);
    await until(() => screen(all.current!) == 'quiet one', 'the other one');

    var empty = false;
    all.onEmpty = () => empty = true;
    all.close(all.current!);
    await until(() => all.current?.id == 2, 'the one that is left');
    all.close(all.current!);
    await until(() => empty, 'the end');
  });

  test('the past is written in the width it was printed for', () async {
    final pc = await FakeComputer.start();
    // The shell draws its prompt of two lines again: one up, then all of it.
    // In a wider terminal it is one line, and the answer above would be gone.
    final prompt = '${'a-long-computer-name' * 3}:~ me\$ ';
    pc.terminals[1] = 'the answer\r\n$prompt\r\x1b[K\x1b[A$prompt';
    pc.terminals[2] = pc.terminals[1]!;
    final all = Terminals(pc.connect)..size = (50, 30); // as the empty view says
    addTearDown(all.dispose);
    await until(() => all.current != null && screen(all.current!).contains('me\$'), 'the past');
    expect(screen(all.current!), startsWith('the answer'));

    // The phone was turned while another one was shown.
    all.current!.terminal.resize(40, 20);
    all.select(all.byId(1)!);
    await until(() => screen(all.current!).contains('me\$'), 'the past of the other one');
    expect((all.current!.terminal.viewWidth, all.current!.terminal.viewHeight), (40, 20));
    expect(screen(all.current!), startsWith('the answer'));
  });

  test('uses no connection while nobody looks', () async {
    final pc = await FakeComputer.start();
    pc.terminals[1] = 'x';
    final all = Terminals(pc.connect);
    addTearDown(all.dispose);
    await until(() => all.current != null, 'a terminal');
    all.sleep();
    await until(() => pc.sockets.single.closeCode != null, 'the connection to close');
    await Future<void>.delayed(const Duration(milliseconds: 300));
    expect(pc.sockets.length, 1);
    all.wakeUp();
    await until(() => all.connected && pc.sockets.length == 2, 'it to come back');
  });

  group('files', () {
    late Directory dir;
    late FakeComputer pc;
    late Transfers transfers;
    late SavedDevice d;
    final saved = <String, List<int>>{};

    setUp(() async {
      pc = await FakeComputer.start();
      dir = await Directory.systemTemp.createTemp('rw-test');
      addTearDown(() => dir.delete(recursive: true));
      TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger.setMockMethodCallHandler(
        const MethodChannel('plugins.it_nomads.com/flutter_secure_storage'),
        (_) async => null,
      );
      final computers = Computers(DeviceStore(), LanDiscovery());
      transfers = Transfers(computers, keep: (part, name) async {
        saved[name] = await part.readAsBytes();
        await part.delete();
        return 'saved:$name';
      }, partOf: (key) async => File('${dir.path}/$key'));
      d = SavedDevice(id: 'pc', name: 'Desk', os: 'linux', host: '127.0.0.1', port: pc.server.port, token: 't', lastUsed: 0);
    });

    test('a download goes on where the connection broke', () async {
      pc
        ..file = Uint8List.fromList([for (var i = 0; i < 300000; i++) i % 251])
        ..breakAfter = 100000;
      final t = transfers.download(d, const RemoteFile(path: '/data.bin', name: 'data.bin', size: 300000));
      expect(await t.finished, isTrue);
      expect(saved['data.bin'], pc.file);
      expect(pc.ranges, [null, 'bytes=100000-']);
      expect((t.state, t.saved, t.progress), (TransferState.done, 'saved:data.bin', 1.0));
      expect(dir.listSync(), isEmpty);
    });

    test('what the computer refuses is not tried again', () async {
      final t = transfers.download(d, const RemoteFile(path: '/gone', name: 'gone', size: 1));
      expect(await t.finished, isFalse);
      expect((t.state, t.error), (TransferState.failed, 'There is no such file.'));
      expect(pc.ranges.length, 1);
      transfers.clearFinished();
      expect(transfers.all, isEmpty);
    });

    test('an upload arrives whole, and the copy is deleted', () async {
      final copy = File('${dir.path}/copy')..writeAsBytesSync(List.filled(200000, 7));
      final t = transfers.upload(d, (path: copy.path, name: 'صورة.png'), dir: '/work');
      expect(await t.finished, isTrue);
      final (name, to, data) = pc.uploaded.single;
      expect((name, to, data.length), ('صورة.png', '/work', 200000));
      expect(t.result!.path, '/home/me/Downloads/صورة.png');
      await until(() => !copy.existsSync(), 'the copy to go away');
    });

    test('three at a time; the ones that wait can be cancelled', () async {
      pc.file = Uint8List(10);
      final all = [for (var i = 0; i < 5; i++) transfers.download(d, RemoteFile(path: '/data.bin', name: '$i', size: 10))];
      expect([for (final t in all) t.state], [
        TransferState.running, TransferState.running, TransferState.running, TransferState.waiting, TransferState.waiting, //
      ]);
      transfers.cancel(all.last);
      expect(await all.last.finished, isFalse);
      expect(await Future.wait([for (final t in all.take(4)) t.finished]), everyElement(isTrue));
      expect(transfers.all.length, 4);
    });
  });
}
