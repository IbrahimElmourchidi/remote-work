import 'dart:typed_data';
import 'dart:ui' as ui;

import 'agent_connection.dart';

/// Decodes frames into the picture to show. Patches are drawn over the
/// previous picture, so frames must be applied in the order they arrived.
class FrameComposer {
  ui.Image? _image;
  ui.Image? get image => _image;
  bool _disposed = false;

  /// Throws when a patch doesn't fit the current picture or can't be decoded;
  /// the picture stays as it was, and a whole one should be requested.
  Future<void> apply(Frame f) async {
    final base = _image;
    final whole = f.image;
    if (whole != null) {
      _replace(await _decode(whole));
      return;
    }
    if (base == null || base.width != f.width || base.height != f.height) {
      throw StateError('patch for a different picture');
    }
    if (f.patches.isEmpty) return; // only the cursor moved

    final parts = <ui.Image>[];
    try {
      for (final p in f.patches) {
        parts.add(await _decode(p.image));
      }
      final recorder = ui.PictureRecorder();
      final canvas = ui.Canvas(recorder);
      final paint = ui.Paint()..blendMode = ui.BlendMode.src;
      canvas.drawImage(base, ui.Offset.zero, paint);
      for (final (i, p) in f.patches.indexed) {
        canvas.drawImage(parts[i], ui.Offset(p.x.toDouble(), p.y.toDouble()), paint);
      }
      final picture = recorder.endRecording();
      try {
        _replace(await picture.toImage(base.width, base.height));
      } finally {
        picture.dispose();
      }
    } finally {
      for (final p in parts) {
        p.dispose();
      }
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

  void _replace(ui.Image next) {
    if (_disposed) return next.dispose();
    _image?.dispose();
    _image = next;
  }

  void dispose() {
    _disposed = true;
    _image?.dispose();
    _image = null;
  }
}
