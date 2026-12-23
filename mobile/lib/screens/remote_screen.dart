import 'dart:async';
import 'dart:math' as math;
import 'dart:ui' as ui;

import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';
import 'package:wakelock_plus/wakelock_plus.dart';

import '../models/device.dart';
import '../models/quality.dart';
import '../models/traffic.dart';
import '../services/agent_connection.dart';
import '../services/desktop_audio_player.dart';
import '../services/frame_composer.dart';
import '../services/mic_streamer.dart';
import '../widgets/keys_sheet.dart';
import '../widgets/view_sheet.dart';

enum ControlMode { touch, trackpad }

void applyQuality(AgentConnection conn) =>
    conn.setQuality(qualityPresets[QualityChoice.of(internet: conn.viaInternet)]);

/// What each computer showed last, by device id: opening it again shows the
/// same program instead of the whole screen. Kept while the app runs.
final _lastView = <String, ({int screen, WindowInfo? window})>{};

/// Full-screen remote view.
///
/// Gestures
/// * Touch mode: tap = click there, drag = drag with the left button,
///   long-press = right click.
/// * Trackpad mode: slide = move the cursor, tap = click at the cursor,
///   long-press then slide = drag.
/// * Both: two-finger slide = scroll, two-finger tap = right click,
///   pinch = zoom the view.
class RemoteScreen extends StatefulWidget {
  const RemoteScreen({super.key, required this.conn, required this.reconnect});
  final AgentConnection conn;

  /// Opens a new connection to the same computer after this one was lost.
  final Future<AgentConnection> Function() reconnect;

  @override
  State<RemoteScreen> createState() => _RemoteScreenState();
}

class _RemoteScreenState extends State<RemoteScreen> with WidgetsBindingObserver {
  /// Replaced when a lost connection comes back.
  late AgentConnection conn = widget.conn;
  bool _reconnecting = false;

  final _composer = FrameComposer();
  ui.Image? get _image => _composer.image;
  Offset _cursor = const Offset(-1, -1);
  ControlMode _mode = ControlMode.touch;

  // fps counter
  int _framesThisSecond = 0;
  int _fps = 0;
  Timer? _fpsTimer;

  // View transform: the rect the desktop image occupies on screen.
  Size _viewport = Size.zero;
  Rect? _zoomRect; // null = fit to screen

  // Raw pointer bookkeeping (for two-finger tap detection).
  int _activePointers = 0;
  int _maxPointers = 0;
  bool _movedFar = false;
  DateTime _gestureStart = DateTime.now();
  final Map<int, Offset> _downPos = {};

  // Scale-gesture state.
  bool _dragging = false;
  bool _zooming = false;
  double _zoomAtStart = 1;
  Offset _dragOrigin = Offset.zero;
  Offset _scrollAccum = Offset.zero;
  Offset _lpLast = Offset.zero;
  bool _lpDragging = false;

  // Keyboard capture.
  static const _sentinel = '  ';
  final _textCtrl = TextEditingController(text: _sentinel);
  final _textFocus = FocusNode();
  bool _keyboardOpen = false;

  bool _toolbarVisible = true;

  late MicStreamer _mic;
  late DesktopAudioPlayer _sound;

  @override
  void initState() {
    super.initState();
    WidgetsBinding.instance.addObserver(this);
    WakelockPlus.enable();
    SystemChrome.setEnabledSystemUIMode(SystemUiMode.immersiveSticky);
    _fpsTimer = Timer.periodic(const Duration(seconds: 1), (_) {
      if (mounted && _fps != _framesThisSecond) setState(() => _fps = _framesThisSecond);
      _framesThisSecond = 0;
      _pauseWhenForgotten();
    });
    _textCtrl.addListener(_onTextChanged);
    // Sound is on by default, like sitting at the computer, except where it
    // would use mobile data: it takes more than the picture.
    _attach(sound: !conn.viaInternet, view: _lastView[conn.device.id]);
  }

  // ---------------------------------------------------------------- connection

  /// Starts using [conn].
  void _attach({required bool sound, ({int screen, WindowInfo? window})? view}) {
    final c = conn;
    _mic = MicStreamer(c);
    _sound = DesktopAudioPlayer(c);
    // Before the quality, which starts the video: otherwise a picture of the
    // main screen would be sent first.
    if (view?.window case final window?) {
      c.selectWindow(window);
    } else if (view != null && view.screen != 0) {
      c.selectMonitor(view.screen);
    }
    c.onWindowClosed = _onWindowClosed;
    applyQuality(c);
    c.desktopAudioError.addListener(_onSoundError);
    if (sound) _sound.start();
    _pumpFrames(c);
    c.closed.then((_) => _onLost());
  }

  /// Mobile networks drop connections all the time: come back on our own,
  /// with the same screen, sound and microphone as before.
  Future<void> _onLost() async {
    if (!mounted || _reconnecting) return;
    final route = ModalRoute.of(context);
    if (route == null || !route.isActive) return; // already leaving
    // Sheets and menus belong to the old connection.
    Navigator.of(context).popUntil((r) => r == route);

    final old = conn;
    final view = (screen: old.activeMonitor.value, window: old.activeWindow.value);
    // While paused they are stopped already; what they were is in *WasOn.
    if (!_still) {
      _soundWasOn = _sound.active.value;
      _micWasOn = _mic.active.value;
    }
    old.desktopAudioError.removeListener(_onSoundError);
    final (mic, player) = (_mic, _sound);
    setState(() => _reconnecting = true);
    await mic.dispose();
    await player.dispose();

    AgentConnection? next;
    Object? error;
    for (var i = 0; i < _reconnectDelays.length && next == null; i++) {
      await Future<void>.delayed(_reconnectDelays[i]);
      // Nobody is looking, and a sleeping phone has no network: wait.
      if (_inBackground) await (_resumed = Completer<void>()).future;
      if (!mounted || !route.isActive) return;
      try {
        next = await widget.reconnect();
      } on AgentAuthException catch (e) {
        error = e; // forgotten on the computer: trying again won't help
        break;
      } catch (e) {
        error = e;
      }
    }
    if (!mounted || !route.isActive) {
      next?.close();
      return;
    }
    if (next == null) {
      ScaffoldMessenger.of(context).showSnackBar(SnackBar(content: Text('Disconnected. $error')));
      Navigator.of(context)
        ..popUntil((r) => r == route)
        ..pop();
      return;
    }
    // Left the house meanwhile: don't take the sound along onto mobile data.
    if (next.viaInternet && !old.viaInternet) _soundWasOn = false;
    setState(() {
      conn = next!;
      _reconnecting = false;
    });
    _attach(sound: _soundWasOn && !_still, view: view);
    if (_still) {
      conn.setPaused(true);
    } else if (_micWasOn) {
      _mic.start();
    }
  }

  static const _reconnectDelays = [
    Duration(milliseconds: 300),
    Duration(seconds: 1),
    Duration(seconds: 2),
    Duration(seconds: 4),
    Duration(seconds: 8),
    Duration(seconds: 15),
  ];

  // ---------------------------------------------------------------- pausing

  bool _inBackground = false;
  bool _paused = false; // by the user, or because nobody was using it
  bool _forgotten = false; // the second of these
  Completer<void>? _resumed; // completed when the app is visible again
  Timer? _hangUp;
  bool _soundWasOn = false;
  bool _micWasOn = false;

  /// Nothing is shown or heard, so nothing should be sent either.
  bool get _still => _inBackground || _paused;

  /// Stops or restarts video, sound and pings. The connection stays open for an
  /// instant resume.
  void _setStill({bool? background, bool? paused}) {
    final before = _still;
    _inBackground = background ?? _inBackground;
    _paused = paused ?? _paused;
    if (_reconnecting || before == _still) return; // or it is applied when connected
    conn.setPaused(_still);
    if (_still) {
      _soundWasOn = _sound.active.value;
      _micWasOn = _mic.active.value;
      _sound.stop();
      _mic.stop(); // Android stops background mic access anyway
    } else {
      if (_soundWasOn) _sound.start();
      if (_micWasOn) _mic.start();
    }
  }

  void _pause({bool forgotten = false}) {
    _setStill(paused: true);
    setState(() => _forgotten = forgotten);
  }

  void _resume() {
    _lastTouch = DateTime.now();
    _setStill(paused: false);
    setState(() {});
  }

  DateTime _lastTouch = DateTime.now();
  static const _forgottenAfter = Duration(minutes: 3);

  /// A screen left open keeps using mobile data for every blinking cursor.
  void _pauseWhenForgotten() {
    if (!mounted || _still || _reconnecting || !conn.viaInternet) return;
    if (_mic.active.value || _sound.active.value) return; // on a call, or listening
    final last = conn.lastInput.isAfter(_lastTouch) ? conn.lastInput : _lastTouch;
    if (DateTime.now().difference(last) > _forgottenAfter) _pause(forgotten: true);
  }

  @override
  void didChangeAppLifecycleState(AppLifecycleState state) {
    if (state == AppLifecycleState.detached) {
      // Swiped away. This code lives on to receive messages, but not here.
      Navigator.of(context).popUntil((r) => r.isFirst);
      conn.close();
      return;
    }
    final background = state == AppLifecycleState.paused || state == AppLifecycleState.hidden;
    if (background && !_inBackground) {
      _setStill(background: true);
      // Away for longer: hang up, and connect again when the app is back.
      _hangUp = Timer(const Duration(minutes: 1), () => conn.close());
    } else if (state == AppLifecycleState.resumed && _inBackground) {
      _hangUp?.cancel();
      _lastTouch = DateTime.now();
      _setStill(background: false);
      _resumed?.complete();
      _resumed = null;
    }
  }

  @override
  void dispose() {
    WidgetsBinding.instance.removeObserver(this);
    _fpsTimer?.cancel();
    _hangUp?.cancel();
    _lastView[conn.device.id] = (screen: conn.activeMonitor.value, window: conn.activeWindow.value);
    _textCtrl.dispose();
    _textFocus.dispose();
    _composer.dispose();
    if (!_reconnecting) {
      _mic.dispose();
      conn.desktopAudioError.removeListener(_onSoundError);
      _sound.dispose();
    }
    conn.close();
    WakelockPlus.disable();
    SystemChrome.setEnabledSystemUIMode(SystemUiMode.edgeToEdge);
    super.dispose();
  }

  /// Decodes frames one at a time and acks each after it's on screen.
  Future<void> _pumpFrames(AgentConnection c) async {
    await for (final f in c.frames) {
      if (!identical(c, conn)) break; // left over from a lost connection
      try {
        await _composer.apply(f);
        if (!mounted) break;
        setState(() => _cursor = Offset(f.cursorX, f.cursorY));
        _framesThisSecond++;
      } catch (e) {
        debugPrint('frame decode failed: $e');
        if (!mounted) break;
        applyQuality(c); // asks for a whole picture
      }
      c.ackFrame(f.id);
    }
  }

  // ---------------------------------------------------------------- geometry

  Rect get _fitRect {
    final img = _image;
    if (img == null || _viewport.isEmpty) return Offset.zero & _viewport;
    final s = math.min(_viewport.width / img.width, _viewport.height / img.height);
    final w = img.width * s, h = img.height * s;
    return Rect.fromLTWH((_viewport.width - w) / 2, (_viewport.height - h) / 2, w, h);
  }

  Rect get _imageRect => _zoomRect ?? _fitRect;

  double get _zoom => _imageRect.width / math.max(_fitRect.width, 1);

  /// Screen position → normalized desktop position.
  Offset _toDesktop(Offset p) {
    final r = _imageRect;
    return Offset(
      ((p.dx - r.left) / r.width).clamp(0.0, 1.0),
      ((p.dy - r.top) / r.height).clamp(0.0, 1.0),
    );
  }

  void _applyZoom(double zoom, Offset focal, Offset pan) {
    final fit = _fitRect;
    final cur = _imageRect;
    zoom = zoom.clamp(1.0, 6.0);
    if (zoom <= 1.01) {
      setState(() => _zoomRect = null);
      return;
    }
    final w = fit.width * zoom, h = fit.height * zoom;
    var left = focal.dx - (focal.dx - cur.left) * (w / cur.width) + pan.dx;
    var top = focal.dy - (focal.dy - cur.top) * (h / cur.height) + pan.dy;
    left = w <= _viewport.width ? (_viewport.width - w) / 2 : left.clamp(_viewport.width - w, 0.0);
    top = h <= _viewport.height ? (_viewport.height - h) / 2 : top.clamp(_viewport.height - h, 0.0);
    setState(() => _zoomRect = Rect.fromLTWH(left, top, w, h));
  }

  // ---------------------------------------------------------------- gestures

  void _onPointerDown(PointerDownEvent e) {
    if (_activePointers == 0) {
      _maxPointers = 0;
      _movedFar = false;
      _gestureStart = DateTime.now();
      _downPos.clear();
    }
    _activePointers++;
    _maxPointers = math.max(_maxPointers, _activePointers);
    _downPos[e.pointer] = e.localPosition;
  }

  void _onPointerMove(PointerMoveEvent e) {
    final start = _downPos[e.pointer];
    if (start != null && (e.localPosition - start).distance > 14) _movedFar = true;
  }

  void _onPointerUp(PointerEvent e) {
    _activePointers = math.max(0, _activePointers - 1);
    if (_activePointers == 0 &&
        _maxPointers == 2 &&
        !_movedFar &&
        DateTime.now().difference(_gestureStart) < const Duration(milliseconds: 300)) {
      // Two-finger tap → right click.
      if (_mode == ControlMode.touch && _downPos.isNotEmpty) {
        final mid = _downPos.values.reduce((a, b) => a + b) / _downPos.length.toDouble();
        final d = _toDesktop(mid);
        conn.moveTo(d.dx, d.dy);
      }
      conn.button('right', 'click');
      HapticFeedback.lightImpact();
    }
  }

  void _onTapUp(TapUpDetails d) {
    if (_maxPointers > 1) return; // part of a two-finger tap
    if (_mode == ControlMode.touch) {
      final p = _toDesktop(d.localPosition);
      conn.moveTo(p.dx, p.dy);
    }
    conn.button('left', 'click');
  }

  void _onLongPressStart(LongPressStartDetails d) {
    HapticFeedback.mediumImpact();
    if (_mode == ControlMode.touch) {
      final p = _toDesktop(d.localPosition);
      conn.moveTo(p.dx, p.dy);
      conn.button('right', 'click');
    } else {
      _lpDragging = true;
      _lpLast = d.localPosition;
      conn.button('left', 'down');
    }
  }

  void _onLongPressMove(LongPressMoveUpdateDetails d) {
    if (!_lpDragging) return;
    _moveRelative(d.localPosition - _lpLast);
    _lpLast = d.localPosition;
  }

  void _onLongPressEnd(LongPressEndDetails d) {
    if (_lpDragging) conn.button('left', 'up');
    _lpDragging = false;
  }

  void _onScaleStart(ScaleStartDetails d) {
    _dragging = false;
    _zooming = false;
    _zoomAtStart = _zoom;
    _dragOrigin = d.localFocalPoint;
    _scrollAccum = Offset.zero;
  }

  void _onScaleUpdate(ScaleUpdateDetails d) {
    if (d.pointerCount >= 2) {
      if (_dragging) {
        conn.button('left', 'up');
        _dragging = false;
      }
      if (!_zooming && (d.scale - 1).abs() > 0.08) _zooming = true;
      if (_zooming) {
        _applyZoom(_zoomAtStart * d.scale, d.localFocalPoint, d.focalPointDelta);
      } else {
        _scroll(d.focalPointDelta);
      }
      return;
    }
    if (_maxPointers > 1 || d.pointerCount != 1) return;

    if (_mode == ControlMode.touch) {
      if (!_dragging) {
        final o = _toDesktop(_dragOrigin);
        conn.moveTo(o.dx, o.dy);
        conn.button('left', 'down');
        _dragging = true;
      }
      final p = _toDesktop(d.localFocalPoint);
      conn.moveTo(p.dx, p.dy);
    } else {
      _moveRelative(d.focalPointDelta);
    }
  }

  void _onScaleEnd(ScaleEndDetails d) {
    if (_dragging) conn.button('left', 'up');
    _dragging = false;
    _zooming = false;
  }

  /// Trackpad-style movement with mild acceleration.
  void _moveRelative(Offset delta) {
    final window = conn.activeWindow.value;
    final mons = conn.monitors.value;
    final idx = conn.activeMonitor.value;
    final deskW = window != null
        ? window.width
        : idx == AgentConnection.allMonitors
        ? mons.fold<int>(0, (sum, m) => sum + m.width)
        : (mons.isNotEmpty && idx >= 0 && idx < mons.length ? mons[idx].width : 1920);
    final pxPerPoint = deskW / math.max(_imageRect.width, 1);
    final accel = 1.0 + math.min(delta.distance / 12, 2.0);
    final v = delta * pxPerPoint * accel;
    final dx = v.dx.round(), dy = v.dy.round();
    if (dx != 0 || dy != 0) conn.moveBy(dx, dy);
  }

  /// Natural scrolling: content follows the fingers.
  void _scroll(Offset delta) {
    const step = 22.0;
    _scrollAccum -= delta;
    var sx = 0, sy = 0;
    while (_scrollAccum.dy.abs() >= step) {
      final s = _scrollAccum.dy.sign;
      sy += s.toInt();
      _scrollAccum = Offset(_scrollAccum.dx, _scrollAccum.dy - s * step);
    }
    while (_scrollAccum.dx.abs() >= step) {
      final s = _scrollAccum.dx.sign;
      sx += s.toInt();
      _scrollAccum = Offset(_scrollAccum.dx - s * step, _scrollAccum.dy);
    }
    if (sx != 0 || sy != 0) conn.scroll(sx, sy);
  }

  // ---------------------------------------------------------------- keyboard

  /// The hidden text field always holds [_sentinel]. Typed text appears after
  /// it and is forwarded; deleting into it means backspace. Text that is
  /// still being composed (voice dictation, suggestion bar) is sent only once
  /// the keyboard commits it.
  void _onTextChanged() {
    final v = _textCtrl.value;
    if (v.composing.isValid && !v.composing.isCollapsed) return;
    final t = v.text;
    if (t == _sentinel) return;

    if (t.startsWith(_sentinel)) {
      final added = t.substring(_sentinel.length);
      final parts = added.split('\n');
      for (var i = 0; i < parts.length; i++) {
        if (parts[i].isNotEmpty) conn.text(parts[i]);
        if (i < parts.length - 1) conn.key('enter');
      }
    } else if (_sentinel.startsWith(t)) {
      for (var i = 0; i < _sentinel.length - t.length; i++) {
        conn.key('backspace');
      }
    } else {
      // Keyboard replaced the whole value (e.g. autocorrect); send what we can.
      final trimmed = t.trimLeft();
      if (trimmed.isNotEmpty) conn.text(trimmed);
    }
    _textCtrl.value = const TextEditingValue(
      text: _sentinel,
      selection: TextSelection.collapsed(offset: _sentinel.length),
    );
  }

  void _toggleKeyboard() {
    setState(() => _keyboardOpen = !_keyboardOpen);
    if (_keyboardOpen) {
      _textFocus.requestFocus();
      SystemChannels.textInput.invokeMethod('TextInput.show');
    } else {
      _textFocus.unfocus();
    }
  }

  // ---------------------------------------------------------------- view, sound & mic

  void _notice(String text) => ScaffoldMessenger.of(context)
    ..hideCurrentSnackBar()
    ..showSnackBar(SnackBar(content: Text(text)));

  void _onWindowClosed() {
    if (!mounted) return;
    setState(() => _zoomRect = null);
    _notice('That window was closed. Showing the main screen.');
  }

  void _toggleSound() {
    HapticFeedback.selectionClick();
    if (_sound.active.value) {
      _sound.stop();
      return;
    }
    _sound.start();
    if (conn.viaInternet) _notice('Sound uses up to 0.7 GB an hour, on top of the picture.');
  }

  void _onSoundError() {
    final err = conn.desktopAudioError.value;
    if (err == null || !mounted) return;
    _sound.stop();
    ScaffoldMessenger.of(context).showSnackBar(SnackBar(content: Text('Computer sound: $err')));
  }

  Future<void> _toggleMic() async {
    HapticFeedback.mediumImpact();
    if (_mic.active.value) {
      await _mic.stop();
      return;
    }
    final err = await _mic.start();
    if (err != null && mounted) {
      ScaffoldMessenger.of(context).showSnackBar(SnackBar(content: Text(err)));
    }
  }

  // ---------------------------------------------------------------- sheets

  void _showKeys() {
    showModalBottomSheet<void>(
      context: context,
      showDragHandle: true,
      builder: (_) => KeysSheet(conn: conn),
    );
  }

  void _showDisplay() {
    showModalBottomSheet<void>(
      context: context,
      showDragHandle: true,
      builder: (ctx) => _DisplaySheet(conn: conn),
    );
  }

  void _showViews() {
    showModalBottomSheet<void>(
      context: context,
      showDragHandle: true,
      isScrollControlled: true,
      builder: (ctx) => ViewSheet(conn: conn, onChanged: () => setState(() => _zoomRect = null)),
    );
  }

  // ---------------------------------------------------------------- build

  @override
  Widget build(BuildContext context) {
    final scheme = Theme.of(context).colorScheme;
    return Scaffold(
      backgroundColor: Colors.black,
      body: Listener(
        behavior: HitTestBehavior.translucent,
        onPointerDown: (_) => _lastTouch = DateTime.now(),
        child: Stack(
        children: [
          Positioned.fill(
            child: LayoutBuilder(builder: (context, box) {
              final size = box.biggest;
              if (size != _viewport) {
                _viewport = size;
                _zoomRect = null;
              }
              return Listener(
                onPointerDown: _onPointerDown,
                onPointerMove: _onPointerMove,
                onPointerUp: _onPointerUp,
                onPointerCancel: _onPointerUp,
                child: GestureDetector(
                  behavior: HitTestBehavior.opaque,
                  onTapUp: _onTapUp,
                  onLongPressStart: _onLongPressStart,
                  onLongPressMoveUpdate: _onLongPressMove,
                  onLongPressEnd: _onLongPressEnd,
                  onScaleStart: _onScaleStart,
                  onScaleUpdate: _onScaleUpdate,
                  onScaleEnd: _onScaleEnd,
                  child: CustomPaint(
                    size: size,
                    painter: _DesktopPainter(_image, _imageRect, _cursor),
                  ),
                ),
              );
            }),
          ),
          if (_image == null && !_reconnecting) const Center(child: CircularProgressIndicator()),

          // Off-screen text field that receives the phone keyboard.
          Positioned(
            left: -1000,
            top: 0,
            width: 200,
            child: TextField(
              controller: _textCtrl,
              focusNode: _textFocus,
              autocorrect: false,
              enableSuggestions: true,
              keyboardType: TextInputType.multiline,
              maxLines: null,
              onTapOutside: (_) {},
            ),
          ),

          // Stats chip.
          Positioned(
            top: MediaQuery.paddingOf(context).top + 8,
            left: 12,
            child: _StatsChip(fps: _fps, conn: conn),
          ),

          // Toolbar.
          Positioned(
            left: 0,
            right: 0,
            bottom: MediaQuery.paddingOf(context).bottom + 12,
            child: Center(
              child: AnimatedSwitcher(
                duration: const Duration(milliseconds: 180),
                child: _toolbarVisible
                    ? _Toolbar(
                        key: const ValueKey('bar'),
                        conn: conn,
                        mic: _mic,
                        onMic: _toggleMic,
                        sound: _sound,
                        onSound: _toggleSound,
                        onView: _showViews,
                        onPause: _pause,
                        mode: _mode,
                        keyboardOpen: _keyboardOpen,
                        onKeyboard: _toggleKeyboard,
                        onMode: () => setState(() => _mode =
                            _mode == ControlMode.touch ? ControlMode.trackpad : ControlMode.touch),
                        onKeys: _showKeys,
                        onDisplay: _showDisplay,
                        onHide: () => setState(() => _toolbarVisible = false),
                        onClose: () => Navigator.of(context).pop(),
                      )
                    : IconButton.filledTonal(
                        key: const ValueKey('handle'),
                        onPressed: () => setState(() => _toolbarVisible = true),
                        icon: const Icon(Icons.keyboard_arrow_up),
                        style: IconButton.styleFrom(
                          backgroundColor: scheme.surfaceContainerHigh.withValues(alpha: 0.7),
                        ),
                      ),
              ),
            ),
          ),

          if (_paused && !_reconnecting)
            Positioned.fill(child: _PausedCover(forgotten: _forgotten, onResume: _resume, onLeave: () => Navigator.of(context).pop())),

          // Covers everything: there is no connection to control anything with.
          if (_reconnecting)
            Positioned.fill(
              child: ColoredBox(
                color: Colors.black54,
                child: Center(
                  child: Card(
                    child: Padding(
                      padding: const EdgeInsets.fromLTRB(24, 18, 12, 18),
                      child: Row(mainAxisSize: MainAxisSize.min, children: [
                        const SizedBox.square(dimension: 22, child: CircularProgressIndicator(strokeWidth: 3)),
                        const SizedBox(width: 16),
                        const Text('Reconnecting…'),
                        const SizedBox(width: 12),
                        TextButton(onPressed: () => Navigator.of(context).pop(), child: const Text('Leave')),
                      ]),
                    ),
                  ),
                ),
              ),
            ),
        ],
        ),
      ),
    );
  }
}

/// Shown over the last picture while the video is paused.
class _PausedCover extends StatelessWidget {
  const _PausedCover({required this.forgotten, required this.onResume, required this.onLeave});
  final bool forgotten;
  final VoidCallback onResume, onLeave;

  @override
  Widget build(BuildContext context) {
    final text = Theme.of(context).textTheme;
    return GestureDetector(
      behavior: HitTestBehavior.opaque,
      onTap: onResume,
      child: ColoredBox(
        color: Colors.black54,
        child: Center(
          child: Card(
            margin: const EdgeInsets.all(24),
            child: Padding(
              padding: const EdgeInsets.fromLTRB(24, 20, 24, 12),
              child: Column(mainAxisSize: MainAxisSize.min, children: [
                const Icon(Icons.pause_circle_outline, size: 40),
                const SizedBox(height: 8),
                Text('Paused', style: text.titleMedium),
                const SizedBox(height: 6),
                ConstrainedBox(
                  constraints: const BoxConstraints(maxWidth: 320),
                  child: Text(
                    '${forgotten ? 'You haven\'t touched it for 3 minutes, so the picture stopped to save data. ' : ''}'
                    'The computer keeps working, and its messages still arrive as notifications.',
                    textAlign: TextAlign.center,
                    style: text.bodyMedium,
                  ),
                ),
                const SizedBox(height: 12),
                Row(mainAxisSize: MainAxisSize.min, children: [
                  TextButton(onPressed: onLeave, child: const Text('Disconnect')),
                  const SizedBox(width: 8),
                  FilledButton(onPressed: onResume, child: const Text('Continue')),
                ]),
              ]),
            ),
          ),
        ),
      ),
    );
  }
}

class _DesktopPainter extends CustomPainter {
  _DesktopPainter(this.image, this.rect, this.cursor);
  final ui.Image? image;
  final Rect rect;
  final Offset cursor;

  @override
  void paint(Canvas canvas, Size size) {
    final img = image;
    if (img == null) return;
    paintImage(
      canvas: canvas,
      rect: rect,
      image: img,
      fit: BoxFit.fill,
      filterQuality: FilterQuality.medium,
    );
    if (cursor.dx < 0 || cursor.dy < 0 || cursor.dx > 1 || cursor.dy > 1) return;
    final p = Offset(rect.left + cursor.dx * rect.width, rect.top + cursor.dy * rect.height);
    const s = 1.1;
    final path = Path()
      ..moveTo(p.dx, p.dy)
      ..lineTo(p.dx, p.dy + 17 * s)
      ..lineTo(p.dx + 4.5 * s, p.dy + 13 * s)
      ..lineTo(p.dx + 7.5 * s, p.dy + 19.5 * s)
      ..lineTo(p.dx + 10 * s, p.dy + 18.5 * s)
      ..lineTo(p.dx + 7 * s, p.dy + 12 * s)
      ..lineTo(p.dx + 12.5 * s, p.dy + 12 * s)
      ..close();
    canvas.drawPath(path, Paint()..color = Colors.white);
    canvas.drawPath(
      path,
      Paint()
        ..color = Colors.black
        ..style = PaintingStyle.stroke
        ..strokeWidth = 1.2,
    );
  }

  @override
  bool shouldRepaint(_DesktopPainter old) =>
      old.image != image || old.rect != rect || old.cursor != cursor;
}

class _StatsChip extends StatelessWidget {
  const _StatsChip({required this.fps, required this.conn});
  final int fps;
  final AgentConnection conn;

  @override
  Widget build(BuildContext context) {
    return ListenableBuilder(
      listenable: Listenable.merge([conn.latencyMs, conn.traffic]),
      builder: (context, _) {
        final ms = conn.latencyMs.value;
        final t = conn.traffic.value;
        final color = ms == null
            ? Colors.grey
            : ms < 60
                ? Colors.greenAccent
                : ms < 150
                    ? Colors.amberAccent
                    : Colors.redAccent;
        return DecoratedBox(
          decoration: BoxDecoration(
            color: Colors.black.withValues(alpha: 0.55),
            borderRadius: BorderRadius.circular(16),
          ),
          child: Padding(
            padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 5),
            child: Row(mainAxisSize: MainAxisSize.min, children: [
              Icon(Icons.circle, size: 8, color: color),
              const SizedBox(width: 6),
              Text(
                [
                  '${conn.device.name} · ${ms ?? '–'} ms · $fps fps',
                  if (t != null)
                    '↓ ${formatBytes(t.downloaded)}  ↑ ${formatBytes(t.uploaded)}  ·  ${formatBytes(t.bytesPerHour)}/hour',
                ].join('\n'),
                style: const TextStyle(color: Colors.white, fontSize: 12, height: 1.35),
              ),
            ]),
          ),
        );
      },
    );
  }
}

class _Toolbar extends StatelessWidget {
  const _Toolbar({
    super.key,
    required this.conn,
    required this.mic,
    required this.onMic,
    required this.sound,
    required this.onSound,
    required this.onView,
    required this.onPause,
    required this.mode,
    required this.keyboardOpen,
    required this.onKeyboard,
    required this.onMode,
    required this.onKeys,
    required this.onDisplay,
    required this.onHide,
    required this.onClose,
  });

  final AgentConnection conn;
  final MicStreamer mic;
  final VoidCallback onMic;
  final DesktopAudioPlayer sound;
  final VoidCallback onSound;
  final VoidCallback onView, onPause;
  final ControlMode mode;
  final bool keyboardOpen;
  final VoidCallback onKeyboard, onMode, onKeys, onDisplay, onHide, onClose;

  @override
  Widget build(BuildContext context) {
    final scheme = Theme.of(context).colorScheme;
    Widget btn(IconData icon, String tip, VoidCallback onTap, {bool active = false}) => IconButton(
          tooltip: tip,
          onPressed: onTap,
          isSelected: active,
          icon: Icon(icon),
          color: active ? scheme.primary : scheme.onSurface,
        );
    return Material(
      color: scheme.surfaceContainerHigh.withValues(alpha: 0.88),
      shape: const StadiumBorder(),
      elevation: 6,
      child: Padding(
        padding: const EdgeInsets.symmetric(horizontal: 6, vertical: 2),
        // Narrow phones: slide to the buttons that don't fit.
        child: SingleChildScrollView(
          scrollDirection: Axis.horizontal,
          child: Row(mainAxisSize: MainAxisSize.min, children: [
            // What saves the most data comes first: it must be visible on every phone.
            btn(Icons.pause, 'Pause to save data', onPause),
            ValueListenableBuilder(
              valueListenable: conn.activeWindow,
              builder: (context, window, _) => btn(
                window == null ? Icons.desktop_windows_outlined : Icons.web_asset,
                'Choose a program or a screen',
                onView,
                active: window != null,
              ),
            ),
            btn(Icons.keyboard_outlined, 'Keyboard', onKeyboard, active: keyboardOpen),
            btn(
              mode == ControlMode.touch ? Icons.touch_app_outlined : Icons.mouse_outlined,
              mode == ControlMode.touch ? 'Touch mode' : 'Trackpad mode',
              onMode,
            ),
            btn(Icons.keyboard_command_key, 'Special keys', onKeys),
            ValueListenableBuilder(
              valueListenable: sound.active,
              builder: (context, on, _) => btn(
                on ? Icons.volume_up_outlined : Icons.volume_off_outlined,
                on ? 'Mute computer sound' : 'Play computer sound here',
                onSound,
                active: on,
              ),
            ),
            _MicButton(mic: mic, onTap: onMic),
            btn(Icons.tune, 'Quality and data', onDisplay),
            btn(Icons.keyboard_arrow_down, 'Hide', onHide),
            btn(Icons.close, 'Disconnect', onClose),
          ]),
        ),
      ),
    );
  }
}

/// Mic on/off with a live level ring.
class _MicButton extends StatelessWidget {
  const _MicButton({required this.mic, required this.onTap});
  final MicStreamer mic;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    return ValueListenableBuilder(
      valueListenable: mic.active,
      builder: (context, on, _) => ValueListenableBuilder(
        valueListenable: mic.level,
        builder: (context, level, _) {
          final glow = on ? (0.25 + math.min(level * 2.5, 1.0) * 0.75) : 0.0;
          return Container(
            decoration: BoxDecoration(
              shape: BoxShape.circle,
              color: on ? Colors.redAccent.withValues(alpha: 0.18 + glow * 0.3) : null,
              border: on ? Border.all(color: Colors.redAccent.withValues(alpha: glow), width: 2) : null,
            ),
            child: IconButton(
              tooltip: on ? 'Stop microphone' : 'Send microphone to computer',
              onPressed: onTap,
              icon: Icon(on ? Icons.mic : Icons.mic_none, color: on ? Colors.redAccent : null),
            ),
          );
        },
      ),
    );
  }
}

class _DisplaySheet extends StatefulWidget {
  const _DisplaySheet({required this.conn});
  final AgentConnection conn;

  @override
  State<_DisplaySheet> createState() => _DisplaySheetState();
}

class _DisplaySheetState extends State<_DisplaySheet> {
  @override
  Widget build(BuildContext context) {
    final conn = widget.conn;
    final text = Theme.of(context).textTheme;
    final internet = conn.viaInternet;
    final chosen = QualityChoice.of(internet: internet);
    return SafeArea(
      child: Padding(
        padding: const EdgeInsets.fromLTRB(20, 0, 20, 20),
        child: Column(mainAxisSize: MainAxisSize.min, crossAxisAlignment: CrossAxisAlignment.start, children: [
          Text(internet ? 'Quality over the internet' : 'Quality on this network', style: text.titleMedium),
          const SizedBox(height: 10),
          SegmentedButton<int>(
            segments: [
              for (final (i, p) in qualityPresets.indexed) ButtonSegment(value: i, label: Text(p.name)),
            ],
            selected: {chosen},
            showSelectedIcon: false,
            onSelectionChanged: (s) {
              setState(() => QualityChoice.set(s.first, internet: internet));
              applyQuality(conn);
            },
          ),
          const SizedBox(height: 4),
          Text(internet ? qualityPresets[chosen].hint : 'Data limits apply only over the internet.', style: text.bodySmall),
          ValueListenableBuilder(
            valueListenable: conn.traffic,
            builder: (context, t, _) => t == null
                ? const SizedBox.shrink()
                : Padding(
                    padding: const EdgeInsets.only(top: 12),
                    child: Text(
                      'Using ${formatBytes(t.bytesPerSecond)}/s now. This session: ${formatBytes(t.downloaded + t.uploaded)} '
                      'in ${t.seconds ~/ 60} min, about ${formatBytes(t.bytesPerHour)} per hour.',
                      style: text.bodySmall,
                    ),
                  ),
          ),
        ]),
      ),
    );
  }
}
