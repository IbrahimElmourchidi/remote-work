import 'dart:typed_data';
import 'dart:ui' as ui;

import 'agent_connection.dart';

/// Decodes frames into the picture to show: the whole view and, while zoomed in,
/// a sharper picture of a part of it. Frames must be applied in the order they
/// arrived, because most of them only hold what changed.
class FrameComposer {
  ui.Image? _view, _detail;
  ui.Rect? _region;
  bool _disposed = false;

  /// The whole view. Not up to date outside of [region] while there is one.
  ui.Image? get image => _view;

  /// A part of the view in more detail, and which one (0..1).
  ui.Image? get detail => _detail;
  ui.Rect? get region => _region;

  /// Throws when a patch doesn't fit the current picture or can't be decoded;
  /// the picture stays as it was, and a whole one should be requested.
  Future<void> apply(Frame f) async {
    final whole = f.image;
    if (whole == null) return _change(f);
    final next = await _decode(whole);
    if (_disposed) return next.dispose();
    if (f.region == null) {
      _view?.dispose();
      _view = next;
      _dropDetail();
    } else {
      // Moving on: keep what was seen there in the big picture.
      if (_region != null && _region != f.region) await _keepDetail();
      if (_disposed) return next.dispose();
      _detail?.dispose();
      _detail = next;
      _region = f.region;
    }
  }

  void _dropDetail() {
    _detail?.dispose();
    _detail = null;
    _region = null;
  }

  Future<void> _keepDetail() async {
    final view = _view, detail = _detail, r = _region;
    if (view == null || detail == null || r == null) return;
    final next = await _draw(view.width, view.height, (canvas) {
      canvas.drawImage(view, ui.Offset.zero, _copy);
      canvas.drawImageRect(
        detail,
        ui.Rect.fromLTWH(0, 0, detail.width.toDouble(), detail.height.toDouble()),
        ui.Rect.fromLTWH(r.left * view.width, r.top * view.height, r.width * view.width, r.height * view.height),
        ui.Paint()..filterQuality = ui.FilterQuality.medium,
      );
    });
    if (_disposed) return next.dispose();
    _view = next;
    view.dispose();
  }

  Future<void> _change(Frame f) async {
    final base = _detail ?? _view;
    if (base == null || base.width != f.width || base.height != f.height) {
      throw StateError('patch for a different picture');
    }
    if (f.patches.isEmpty && f.moves.isEmpty) return; // only the cursor moved

    final parts = await Future.wait([for (final p in f.patches) _tryDecode(p.image)]);
    try {
      if (parts.contains(null)) throw const FormatException('a part of the picture is damaged');
      final next = await _draw(base.width, base.height, (canvas) {
        canvas.drawImage(base, ui.Offset.zero, _copy);
        for (final m in f.moves) {
          canvas.drawImageRect(base, m.to.translate(0, m.fromDy.toDouble()), m.to, _copy);
        }
        for (final (i, p) in f.patches.indexed) {
          canvas.drawImage(parts[i]!, ui.Offset(p.x.toDouble(), p.y.toDouble()), _copy);
        }
      });
      if (_disposed) return next.dispose();
      identical(base, _detail) ? _detail = next : _view = next;
      base.dispose();
    } finally {
      for (final p in parts) {
        p?.dispose();
      }
    }
  }

  static final _copy = ui.Paint()
    ..blendMode = ui.BlendMode.src
    ..isAntiAlias = false;

  static Future<ui.Image> _draw(int width, int height, void Function(ui.Canvas) paint) async {
    final recorder = ui.PictureRecorder();
    paint(ui.Canvas(recorder));
    final picture = recorder.endRecording();
    try {
      return await picture.toImage(width, height);
    } finally {
      picture.dispose();
    }
  }

  static Future<ui.Image?> _tryDecode(Uint8List data) async {
    try {
      return await _decode(data);
    } catch (_) {
      return null;
    }
  }

  static Future<ui.Image> _decode(Uint8List data) async {
    final codec = await ui.instantiateImageCodec(data);
    try {
      return (await codec.getNextFrame()).image;
    } finally {
      codec.dispose();
    }
  }

  void dispose() {
    _disposed = true;
    _view?.dispose();
    _view = null;
    _dropDetail();
  }
}
