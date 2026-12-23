// Talks to a real agent. Skipped unless AGENT_PIN is set:
//   AGENT_PIN=123456 flutter test test/live_agent_test.dart
// (AGENT_HOST defaults to 127.0.0.1, AGENT_PORT to 47800.)
import 'dart:async';
import 'dart:io';
import 'dart:math' as math;
import 'dart:typed_data';
import 'dart:ui' show instantiateImageCodec;

import 'package:flutter_test/flutter_test.dart';
import 'package:remote_work/models/device.dart';
import 'package:remote_work/models/quality.dart';
import 'package:remote_work/services/agent_connection.dart';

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

    // Computer sound: format announcement, then ~192 kB/s of PCM. Silence is not
    // sent, so play something: noise too quiet to hear.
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

    // Background pause/resume must not drop the connection.
    again.setPaused(true);
    await Future<void>.delayed(const Duration(milliseconds: 300));
    again.setPaused(false);
    again.close();

    // Messages: one sent while offline is replayed, a live one arrives at once,
    // and reconnecting with the last id replays nothing.
    Future<void> rw(String title) async {
      final r = await Process.run('../target/debug/rw', ['notify', title, 'body'],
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
    expect(got.map((n) => n.title), ['offline message', 'live message']);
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
  }, skip: pin == null ? 'set AGENT_PIN to run against a live agent' : false);
}
