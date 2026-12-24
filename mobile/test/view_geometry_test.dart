import 'dart:ui';

import 'package:flutter_test/flutter_test.dart';
import 'package:remote_work/services/view_geometry.dart';

ViewGeometry phone({bool landscape = true}) => ViewGeometry()
  ..layout(landscape ? const Size(800, 360) : const Size(360, 800), 0)
  ..setPicture(const Size(1920, 1080));

void main() {
  test('zooming keeps the point under the fingers', () {
    final g = phone();
    expect(g.rect.height, 360);
    const at = Offset(300, 200);
    final before = g.toPicture(at);
    g.zoomTo(3, at);
    expect(g.zoom, closeTo(3, 0.001));
    expect((g.toPicture(at) - before).distance, lessThan(0.001));
    g.zoomTo(1, at);
    expect(g.rect.height, 360);
  });

  test('the keyboard covers nothing the user works on', () {
    final g = phone()..focus = const Offset(0.5, 0.9);
    g.layout(const Size(800, 360), 220);
    double line() => g.rect.top + 0.9 * g.rect.height;
    expect(g.rect.height, 360, reason: 'the picture does not shrink');
    expect(line(), inInclusiveRange(0, 140));

    // Zoomed in too, and closing it keeps the zoom.
    g.layout(const Size(800, 360), 0);
    g.zoomTo(2, const Offset(400, 350));
    g.layout(const Size(800, 360), 220);
    expect(g.zoom, closeTo(2, 0.001));
    expect(line(), inInclusiveRange(0, 140));
    g.layout(const Size(800, 360), 0);
    expect(g.zoom, closeTo(2, 0.001));
    expect(g.rect.bottom, greaterThanOrEqualTo(360));

    // Upright there is room for all of it.
    final p = phone(landscape: false)..layout(const Size(360, 800), 340);
    expect(p.rect.top, greaterThan(0));
    expect(p.rect.bottom, lessThan(460));
  });

  test('the picture follows the cursor when zoomed in', () {
    final g = phone();
    expect(g.follow(const Offset(1, 1)), isFalse, reason: 'all of it is visible');
    g.zoomTo(4, Offset.zero);
    expect(g.follow(const Offset(0.9, 0.9)), isTrue);
    final at = g.rect.topLeft + Offset(0.9 * g.rect.width, 0.9 * g.rect.height);
    expect(const Rect.fromLTWH(0, 0, 800, 360).contains(at), isTrue);
    expect(g.follow(const Offset(0.9, 0.9)), isFalse);
    expect(g.follow(const Offset(-1, -1)), isFalse, reason: 'on another screen');
  });

  test('asks for the visible part only, and not for every small move', () {
    final g = phone();
    expect(g.region(null), isNull);
    g.zoomTo(4, const Offset(400, 180));
    final first = g.region(null)!;
    expect(first.width * first.height, lessThan(0.2));
    expect(first.contains(const Offset(0.5, 0.5)), isTrue);
    g.zoomTo(4, const Offset(400, 180), const Offset(10, 5));
    expect(identical(g.region(first), first), isTrue);
    g.zoomTo(4, const Offset(400, 180), const Offset(300, 0));
    expect(g.region(first), isNot(first));
    // Much closer: the old part has too little detail.
    g.zoomTo(8, const Offset(400, 180), const Offset(-300, 0));
    final close = g.region(first)!;
    expect(close.width * close.height, lessThan(first.width * first.height / 2));
    g.zoomTo(1, Offset.zero);
    expect(g.region(close), isNull);
  });

  test('turning the phone keeps the place', () {
    final g = phone()..zoomTo(3, const Offset(700, 300));
    final center = g.toPicture(const Offset(400, 180));
    g.layout(const Size(360, 800), 0);
    expect(g.zoom, closeTo(3, 0.01));
    expect((g.toPicture(const Offset(180, 400)).dx - center.dx).abs(), lessThan(0.05));
  });
}
