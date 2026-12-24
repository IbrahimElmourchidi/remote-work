import 'dart:math' as math;
import 'dart:ui';

/// Where the computer's picture is on the phone's screen, and what part of it
/// can be seen.
class ViewGeometry {
  Size _screen = Size.zero;
  Size _picture = Size.zero;
  double _covered = 0;

  /// Null = the whole picture fits the screen.
  Rect? _zoomed;

  /// Where the user is working (0..1 of the picture): kept visible above the
  /// keyboard.
  Offset focus = const Offset(0.5, 0.5);

  static const maxZoom = 8.0;

  /// The part of the screen that is not covered.
  Size get free => Size(_screen.width, math.max(_screen.height - _covered, 1));

  /// [covered]: height of the keyboard at the bottom. The zoom stays when it
  /// opens or the phone is turned; only what is visible moves.
  void layout(Size screen, double covered) {
    if (screen == _screen && covered == _covered) return;
    final center = _screen.isEmpty ? focus : toPicture(free.center(Offset.zero));
    final turned = screen != _screen && !_screen.isEmpty;
    final opened = covered > _covered;
    final oldZoom = zoom;
    _screen = screen;
    _covered = covered;
    if (_zoomed == null) return;
    final fit = _fit;
    var r = _zoomed!;
    if (turned) {
      final w = fit.width * oldZoom, h = fit.height * oldZoom;
      r = Rect.fromLTWH(free.width / 2 - center.dx * w, free.height / 2 - center.dy * h, w, h);
    }
    if (opened) {
      final y = r.top + focus.dy * r.height;
      if (y < 0 || y > free.height * 0.8) r = r.translate(0, free.height / 2 - y);
    }
    _zoomed = _clamp(r);
  }

  /// Another picture, e.g. one window instead of the screen, starts unzoomed.
  void setPicture(Size size) {
    if (size.width * _picture.height != size.height * _picture.width) _zoomed = null;
    _picture = size;
  }

  void reset() => _zoomed = null;

  /// The whole picture in the middle of the whole screen.
  Rect get _fit {
    if (_picture.isEmpty || _screen.isEmpty) return Offset.zero & _screen;
    final s = math.min(_screen.width / _picture.width, _screen.height / _picture.height);
    final w = _picture.width * s, h = _picture.height * s;
    return Rect.fromLTWH((_screen.width - w) / 2, (_screen.height - h) / 2, w, h);
  }

  /// The user works at [point] (0..1) now. The picture only moves for it when
  /// the keyboard would hide it: it must not jump at every tap.
  void focusOn(Offset point) {
    if (point.dx < 0 || point.dy < 0 || point.dx > 1 || point.dy > 1) return;
    final y = rect.top + point.dy * rect.height;
    if (_covered > 0 && _zoomed == null && y > free.height * 0.08 && y < free.height * 0.9) return;
    focus = point;
  }

  /// Where the picture is drawn.
  Rect get rect {
    if (_zoomed case final z?) return z;
    final fit = _fit;
    if (_covered == 0) return fit;
    // As large as before; the line being typed must be visible.
    final top = fit.height <= free.height
        ? (free.height - fit.height) / 2
        : (free.height / 2 - focus.dy * fit.height).clamp(free.height - fit.height, 0.0);
    return Rect.fromLTWH(fit.left, top, fit.width, fit.height);
  }

  double get zoom => rect.width / math.max(_fit.width, 1);

  /// Screen position → position in the picture (0..1).
  Offset toPicture(Offset p) {
    final r = rect;
    return Offset(((p.dx - r.left) / r.width).clamp(0.0, 1.0), ((p.dy - r.top) / r.height).clamp(0.0, 1.0));
  }

  Rect _clamp(Rect r) {
    final f = free;
    return Rect.fromLTWH(
      r.width <= f.width ? (f.width - r.width) / 2 : r.left.clamp(f.width - r.width, 0.0),
      r.height <= f.height ? (f.height - r.height) / 2 : r.top.clamp(f.height - r.height, 0.0),
      r.width,
      r.height,
    );
  }

  /// Zooms so that the point under [focal] stays there, and moves by [pan].
  void zoomTo(double zoom, Offset focal, [Offset pan = Offset.zero]) {
    final z = zoom.clamp(1.0, maxZoom);
    final cur = rect;
    if (z <= 1.02) {
      _zoomed = null;
      return;
    }
    final w = _fit.width * z, h = _fit.height * z;
    _zoomed = _clamp(Rect.fromLTWH(
      focal.dx - (focal.dx - cur.left) * (w / cur.width) + pan.dx,
      focal.dy - (focal.dy - cur.top) * (h / cur.height) + pan.dy,
      w,
      h,
    ));
  }

  /// While zoomed in: moves the picture so that [cursor] (0..1) stays away from
  /// the edges. True when something moved.
  bool follow(Offset cursor) {
    final r = _zoomed;
    if (r == null || cursor.dx < 0 || cursor.dy < 0 || cursor.dx > 1 || cursor.dy > 1) return false;
    final f = free;
    final x = r.left + cursor.dx * r.width, y = r.top + cursor.dy * r.height;
    final mx = f.width * 0.18, my = f.height * 0.18;
    final moved = _clamp(r.translate(x.clamp(mx, f.width - mx) - x, y.clamp(my, f.height - my) - y));
    if ((moved.topLeft - r.topLeft).distance < 0.5) return false;
    _zoomed = moved;
    return true;
  }

  /// The part of the picture (0..1) worth sending in detail; null = all of it.
  /// Returns [current] while that is still good enough.
  Rect? region(Rect? current) {
    if (zoom < 1.2) return null;
    final r = rect;
    final seen = r.intersect(Offset.zero & free);
    if (seen.width <= 0 || seen.height <= 0) return current;
    final visible = Rect.fromLTRB(
      (seen.left - r.left) / r.width,
      (seen.top - r.top) / r.height,
      (seen.right - r.left) / r.width,
      (seen.bottom - r.top) / r.height,
    );
    if (current != null) {
      const e = 0.001;
      final inside = visible.left >= current.left - e &&
          visible.top >= current.top - e &&
          visible.right <= current.right + e &&
          visible.bottom <= current.bottom + e;
      if (inside && current.width * current.height < visible.width * visible.height * 2.6) return current;
    }
    // Some more around it, so that small movements show no edge.
    final mx = visible.width * 0.12, my = visible.height * 0.12;
    return Rect.fromLTRB(
      math.max(visible.left - mx, 0),
      math.max(visible.top - my, 0),
      math.min(visible.right + mx, 1),
      math.min(visible.bottom + my, 1),
    );
  }
}
