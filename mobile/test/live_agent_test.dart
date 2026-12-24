// Talks to a real agent. Skipped unless AGENT_PIN is set:
//   AGENT_PIN=123456 flutter test test/live_agent_test.dart
// (AGENT_HOST defaults to 127.0.0.1, AGENT_PORT to 47800, AGENT_RW to the debug
// build of `rw`; AGENT_SOUND=0 leaves out the part that plays something.)
import 'dart:async';
import 'dart:convert';
import 'dart:io';
import 'dart:math' as math;
import 'dart:typed_data';
import 'dart:ui' show Rect, instantiateImageCodec;

import 'package:flutter_test/flutter_test.dart';
import 'package:remote_work/models/device.dart';
import 'package:remote_work/models/quality.dart';
import 'package:remote_work/services/agent_connection.dart';
import 'package:remote_work/services/computer_client.dart';

final rwPath = Platform.environment['AGENT_RW'] ?? '../target/debug/rw';

void main() {
  final env = Platform.environment;
  final pin = env['AGENT_PIN'];
  final host = env['AGENT_HOST'] ?? '127.0.0.1';
  final port = int.parse(env['AGENT_PORT'] ?? '47800');
  final agent = lanEndpoint(host, port);

  test('pair, stream, then reconnect with the saved token', () async {
    await expectLater(
      AgentConnection.pair(agent, pin: '000000' == pin ? '111111' : '000000'),
      throwsA(isA<AgentAuthException>().having((e) => e.wrongPin, 'wrongPin', true)),
    );

    final conn = await AgentConnection.pair(agent, pin: pin!);
    expect(conn.newToken, isNotNull);
    expect(conn.encrypted, isTrue);
    expect(conn.device.tls, hasLength(32));
    conn.setQuality(qualityPresets[QualityChoice.of(internet: false)]); // starts the video
    final frames = StreamIterator(conn.frames);
    for (var n = 0; n < 5; n++) {
      await frames.moveNext().timeout(const Duration(seconds: 5));
      final f = frames.current;
      // The first picture is whole; later ones may only hold what changed.
      if (n == 0) expect(f.image, isNotNull);
      for (final jpeg in [?f.image, for (final p in f.patches) p.image]) {
        expect(jpeg.sublist(0, 2), [0xFF, 0xD8]);
      }
      conn.ackFrame(f.id);
    }
    expect(conn.monitors.value, isNotEmpty);

    // One program instead of the screen: a whole picture in its proportions.
    conn.listWindows();
    await Future<void>.delayed(const Duration(milliseconds: 500));
    final window = conn.windows.value!.firstWhere((w) => !w.minimized);
    conn.selectWindow(window);
    do {
      await frames.moveNext().timeout(const Duration(seconds: 5));
      conn.ackFrame(frames.current.id);
    } while (frames.current.image == null);
    final picture = (await (await instantiateImageCodec(frames.current.image!)).getNextFrame()).image;
    expect(picture.width / picture.height, closeTo(window.width / window.height, 0.02));

    // Zoomed in: only that part comes, then everything again.
    conn.selectMonitor(0);
    const middle = Rect.fromLTWH(0.25, 0.25, 0.5, 0.5);
    conn.setRegion(middle);
    Future<Frame> next(bool Function(Frame) wanted) async {
      do {
        await frames.moveNext().timeout(const Duration(seconds: 5));
        conn.ackFrame(frames.current.id);
      } while (!wanted(frames.current));
      return frames.current;
    }

    final part = await next((f) => f.region != null);
    expect((part.region!.left - middle.left).abs(), lessThan(0.01));
    conn.setRegion(null);
    await next((f) => f.image != null && f.region == null);
    await frames.cancel();

    // All screens side by side, then 1 s of a 440 Hz tone as "microphone".
    conn.selectMonitor(AgentConnection.allMonitors);
    conn.audioStart(16000, 1);
    final tone = Uint8List(32000);
    final bd = ByteData.sublistView(tone);
    for (var i = 0; i < 16000; i++) {
      bd.setInt16(i * 2, (8000 * math.sin(2 * math.pi * 440 * i / 16000)).round(), Endian.little);
    }
    conn.sendAudio(Uint8List.sublistView(tone, 0, 16001)); // odd split on purpose
    conn.sendAudio(Uint8List.sublistView(tone, 16001));
    conn.audioStop();
    await Future<void>.delayed(const Duration(milliseconds: 300));
    conn.close();

    // The token is only sent to the computer it belongs to.
    await expectLater(
      AgentConnection.auth(agent, deviceId: 'someone-else', token: conn.newToken!),
      throwsA(isA<AgentUnreachableException>()),
    );
    final again = await AgentConnection.auth(agent, deviceId: conn.device.id, token: conn.newToken!);
    expect(again.device.id, conn.device.id);
    again.setQuality(qualityPresets[QualityChoice.of(internet: false)]);
    await Future<void>.delayed(const Duration(milliseconds: 2500));
    expect(again.latencyMs.value, isNotNull);
    expect(again.traffic.value!.downloaded, greaterThan(1000));
    expect(again.traffic.value!.uploaded, greaterThan(100));

    if (env['AGENT_SOUND'] != '0') {
      await sound(again);
    } else {
      // Whether the computer has sound or first asks its user for permission:
      // the rest goes on meanwhile.
      again.desktopAudioStart();
      await Future<void>.delayed(const Duration(milliseconds: 300));
      final status = Completer<void>();
      again.status.addListener(() => status.isCompleted ? null : status.complete());
      again.getStatus();
      await status.future.timeout(const Duration(seconds: 3), onTimeout: () => fail('starting the sound stopped everything'));
      again.desktopAudioStop();
    }

    // Background pause/resume must not drop the connection.
    again.setPaused(true);
    await Future<void>.delayed(const Duration(milliseconds: 300));
    again.setPaused(false);
    again.close();

    // Another computer with the same address and token would not get far.
    await expectLater(
      AgentConnection.auth(agent, deviceId: conn.device.id, token: conn.newToken!, tls: '0' * 32),
      throwsA(isA<AgentUnreachableException>()),
    );
    await tools(await AgentConnection.auth(agent,
        deviceId: conn.device.id, token: conn.newToken!, tls: conn.device.tls, tools: true));
    await messages(conn, agent, port);
  }, skip: pin == null ? 'set AGENT_PIN to run against a live agent' : false);
}

/// Computer sound: format announcement, then ~192 kB/s of PCM. Silence is not
/// sent, so play something: noise too quiet to hear.
Future<void> sound(AgentConnection again) async {
  final player = await Process.start('pacat', ['--raw', '--rate=48000', '--channels=2', '--format=s16le']);
  player.stdin.add([for (var i = 0; i < 48000 * 3 * 2; i++) ...(i.isEven ? const [3, 0] : const [253, 255])]);
  final format = again.desktopAudioFormat.first;
  var soundBytes = 0;
  final soundSub = again.desktopAudio.listen((c) => soundBytes += c.length);
  again.desktopAudioStart();
  expect(await format.timeout(const Duration(seconds: 3)), (48000, 2));
  await Future<void>.delayed(const Duration(seconds: 1));
  again.desktopAudioStop();
  await soundSub.cancel();
  player.kill();
  expect(soundBytes, greaterThan(100000));
}

/// Without the screen: status, clipboard, terminals, files.
Future<void> tools(AgentConnection c) async {
  Future<T> within<T>(Future<T> f, String what, [String Function()? soFar]) => f.timeout(const Duration(seconds: 10),
      onTimeout: () => fail('no $what${soFar == null ? '' : '; so far: ${jsonEncode(soFar())}'}'));

  final status = Completer<void>();
  c.status.addListener(() => status.isCompleted ? null : status.complete());
  c.getStatus();
  await within(status.future, 'status');
  expect(c.status.value!.memoryTotal, greaterThan(1 << 20));

  final copied = c.clipboard.first;
  c.setClipboard('from the phone, من الموبايل');
  expect(await within(copied, 'clipboard'), 'from the phone, من الموبايل');

  final opened = c.terminalOpened.first;
  final printed = StringBuffer();
  final sub = c.terminalOutput.listen((o) => printed.write(utf8.decode(o.$2, allowMalformed: true)));
  c.openTerminal(cols: 60, rows: 20);
  final id = (await within(opened, 'terminal')).id;
  c.writeTerminal(id, utf8.encode(Platform.isWindows ? 'set /a 40+2 & exit\r' : r'echo "sum: $((40+2))"; exit' '\r'));
  expect(await within(c.terminalClosed.first, 'end of the terminal', () => '$printed'), id);
  expect('$printed', contains(Platform.isWindows ? '42' : 'sum: 42'));
  await sub.cancel();

  final dir = await Directory.systemTemp.createTemp('rw-live');
  try {
    final source = File('${dir.path}/ملف 1.txt')..writeAsStringSync('hello ' * 50000);
    final there = (await c.files.upload(source, 'ملف 1.txt', dir: dir.path))!;
    expect(there.size, 300000);
    final folder = await c.files.list(dir.path);
    expect(folder.entries.map((e) => e.path), contains(there.path));
    final back = File('${dir.path}/back');
    back.writeAsStringSync('hello hel'); // stopped here before
    expect(await c.files.download(there.path, back), isTrue);
    expect(back.readAsStringSync(), source.readAsStringSync());
    await expectLater(c.files.list('${dir.path}/nowhere'), throwsA(isA<FileException>().having((e) => e.lost, 'lost', false)));
  } finally {
    await dir.delete(recursive: true);
  }
  c.close();
}

/// Messages: one sent while offline is replayed, a live one arrives at once,
/// and reconnecting with the last id replays nothing. Questions get answers.
Future<void> messages(AgentConnection conn, Endpoint agent, int port) async {
  Future<void> rw(String title) async {
    final r = await Process.run(rwPath, ['notify', title, 'body'],
        environment: {'REMOTE_WORK_PORT': '$port'});
    expect(r.exitCode, 0, reason: '${r.stderr}');
  }

  await rw('offline message');
  final l1 = await AgentConnection.listen(agent, deviceId: conn.device.id, token: conn.newToken!, afterNotification: 0);
  final got = <AgentNotification>[];
  final sub = l1.notifications.listen(got.add);
  await Future<void>.delayed(const Duration(milliseconds: 400));
  await rw('live message');
  await Future<void>.delayed(const Duration(milliseconds: 400));
  // Others may have been sent before this test.
  expect(got.skip(got.length - 2).map((n) => n.title), ['offline message', 'live message']);
  final before = got.length;

  final asking = Process.run(rwPath, ['ask', 'Which one?', '-o', 'First', '-o', 'Second'],
      environment: {'REMOTE_WORK_PORT': '$port'});
  while (got.length == before) {
    await Future<void>.delayed(const Duration(milliseconds: 50));
  }
  expect(got.last.ask!.options, ['First', 'Second']);
  l1.answer(got.last.id, 'Second');
  final asked = await asking;
  expect((asked.exitCode, '${asked.stdout}'.trim()), (0, 'Second'));
  expect(await l1.answered.first, (got.last.id, 'Second'));
  await sub.cancel();
  l1.close();

  final l2 = await AgentConnection.listen(agent,
      deviceId: conn.device.id, token: conn.newToken!, afterNotification: got.last.id);
  final replay = <AgentNotification>[];
  final sub2 = l2.notifications.listen(replay.add);
  await Future<void>.delayed(const Duration(milliseconds: 500));
  expect(replay, isEmpty);
  await sub2.cancel();
  l2.close();
}
