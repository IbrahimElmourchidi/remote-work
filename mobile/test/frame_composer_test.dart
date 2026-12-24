import 'dart:convert';
import 'dart:typed_data';
import 'dart:ui' as ui;

import 'package:flutter_test/flutter_test.dart';
import 'package:remote_work/services/agent_connection.dart';
import 'package:remote_work/services/frame_composer.dart';

/// A PNG of one color (the decoder accepts any format).
Future<Uint8List> square(int size, ui.Color color) async {
  final r = ui.PictureRecorder();
  ui.Canvas(r).drawRect(ui.Rect.fromLTWH(0, 0, size + 0.0, size + 0.0), ui.Paint()..color = color);
  final image = await r.endRecording().toImage(size, size);
  final data = await image.toByteData(format: ui.ImageByteFormat.png);
  return data!.buffer.asUint8List();
}

Future<int> pixel(ui.Image image, int x, int y) async {
  final d = (await image.toByteData())!;
  return d.getUint32((y * image.width + x) * 4); // RGBA
}

Uint8List message(int kind, List<int> rest) {
  final head = ByteData(13)
    ..setUint8(0, kind)
    ..setUint32(1, 7, Endian.little)
    ..setFloat32(5, 0.5, Endian.little)
    ..setFloat32(9, 0.25, Endian.little);
  return Uint8List.fromList([...head.buffer.asUint8List(), ...rest]);
}

List<int> u16(int v) => [v & 255, v >> 8];

void main() {
  const red = ui.Color(0xFFFF0000), blue = ui.Color(0xFF0000FF);

  testWidgets('draws patches over the previous picture and keeps the rest', (tester) async {
    await tester.runAsync(() async {
      final c = FrameComposer();
      await c.apply(Frame(1, await square(64, red), 0, 0));
      await c.apply(Frame.patch(2, [(x: 16, y: 32, image: await square(16, blue))], 64, 64, 0, 0));
      final image = c.image!;
      expect((image.width, image.height), (64, 64));
      expect(await pixel(image, 20, 40), 0x0000FFFF);
      expect(await pixel(image, 15, 40), 0xFF0000FF);
      expect(await pixel(image, 32, 40), 0xFF0000FF);

      // Only the cursor moved: same picture.
      await c.apply(const Frame.patch(3, [], 64, 64, 0.1, 0.1));
      expect(identical(c.image, image), isTrue);

      // A patch for another size, or a broken one, leaves the picture alone.
      await expectLater(c.apply(const Frame.patch(4, [], 32, 32, 0, 0)), throwsStateError);
      final broken = Uint8List.fromList(utf8.encode('nope'));
      await expectLater(c.apply(Frame.patch(5, [(x: 0, y: 0, image: broken)], 64, 64, 0, 0)), throwsA(anything));
      expect(identical(c.image, image), isTrue);
      c.dispose();
    });
  });

  testWidgets('moves what scrolled before drawing what is new', (tester) async {
    await tester.runAsync(() async {
      final c = FrameComposer();
      await c.apply(Frame(1, await square(64, red), 0, 0));
      await c.apply(Frame.patch(2, [(x: 0, y: 32, image: await square(16, blue))], 64, 64, 0, 0));
      // Everything goes 16 up; the blue square with it.
      await c.apply(const Frame.patch(3, [], 64, 64, 0, 0,
          moves: [(to: ui.Rect.fromLTWH(0, 0, 64, 48), fromDy: 16)]));
      expect(await pixel(c.image!, 4, 20), 0x0000FFFF);
      expect(await pixel(c.image!, 4, 40), 0xFF0000FF);
      expect(await pixel(c.image!, 40, 20), 0xFF0000FF);
      c.dispose();
    });
  });

  testWidgets('a part in more detail lies over the whole view', (tester) async {
    await tester.runAsync(() async {
      const right = ui.Rect.fromLTWH(0.5, 0, 0.5, 1), left = ui.Rect.fromLTWH(0, 0, 0.5, 1);
      final c = FrameComposer();
      await c.apply(Frame(1, await square(64, red), 0, 0));
      await c.apply(Frame(2, await square(32, blue), 0, 0, region: right));
      expect((c.detail!.width, c.region), (32, right));
      expect(await pixel(c.image!, 40, 10), 0xFF0000FF, reason: 'the view itself is as before');

      // Changes belong to the detail now.
      await c.apply(Frame.patch(3, [(x: 0, y: 0, image: await square(16, red))], 32, 32, 0, 0));
      expect(await pixel(c.detail!, 4, 4), 0xFF0000FF);
      expect(await pixel(c.detail!, 20, 20), 0x0000FFFF);

      // Looking elsewhere: what was seen on the right stays, coarser.
      await c.apply(Frame(4, await square(32, blue), 0, 0, region: left));
      expect(c.region, left);
      expect(await pixel(c.image!, 56, 40), 0x0000FFFF);
      expect(await pixel(c.image!, 10, 40), 0xFF0000FF);

      await c.apply(Frame(5, await square(64, red), 0, 0));
      expect((c.detail, c.region), (null, null));
      c.dispose();
    });
  });

  test('reads the wire format of moves and parts', () {
    final f32 = ByteData(16)
      ..setFloat32(0, 0.25, Endian.little)
      ..setFloat32(4, 0.5, Endian.little)
      ..setFloat32(8, 0.5, Endian.little)
      ..setFloat32(12, 0.25, Endian.little);
    final part = AgentConnection.parseFrame(message(5, [...f32.buffer.asUint8List(), 1, 2]))!;
    expect(part.region, const ui.Rect.fromLTWH(0.25, 0.5, 0.5, 0.25));
    expect(part.image, [1, 2]);

    final move = [...u16(8), ...u16(16), ...u16(100), ...u16(50), ...u16(0x10000 - 32)];
    final f = AgentConnection.parseFrame(message(6, [...u16(1600), ...u16(900), ...u16(1), ...move, ...u16(0)]))!;
    expect(f.moves.single, (to: const ui.Rect.fromLTWH(8, 16, 100, 50), fromDy: -32));
    expect(f.width, 1600);
    expect(f.patches, isEmpty);
    expect(AgentConnection.parseFrame(message(6, [...u16(1600), ...u16(900), ...u16(2), ...move])), isNull);
  });

  test('reads the wire format', () {
    final full = AgentConnection.parseFrame(message(1, [0xFF, 0xD8]))!;
    expect((full.id, full.cursorX), (7, 0.5));
    expect(full.image, [0xFF, 0xD8]);

    final part = [...u16(64), ...u16(128), ...u16(3), 0, 0, 1, 2, 3];
    final b = message(4, [...u16(1600), ...u16(900), ...u16(1), ...part.sublist(0, 4), 3, 0, 0, 0, 1, 2, 3]);
    final f = AgentConnection.parseFrame(b)!;
    expect((f.image, f.width, f.height, f.cursorY), (null, 1600, 900, 0.25));
    expect((f.patches.single.x, f.patches.single.y), (64, 128));
    expect(f.patches.single.image, [1, 2, 3]);

    expect(AgentConnection.parseFrame(message(4, [...u16(1), ...u16(1), ...u16(0)]))!.patches, isEmpty);
    // Cut short: ignored instead of crashing.
    expect(AgentConnection.parseFrame(Uint8List.sublistView(b, 0, b.length - 1)), isNull);
    expect(AgentConnection.parseFrame(message(4, u16(1))), isNull);
  });
}
