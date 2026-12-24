import 'dart:async';
import 'dart:math' as math;

import 'package:flutter/foundation.dart' show ValueListenable;
import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';
import 'package:wakelock_plus/wakelock_plus.dart';

import '../models/computer.dart';
import '../models/quality.dart';
import '../models/traffic.dart';
import '../services/agent_connection.dart';
import '../services/desktop_audio_player.dart';
import '../services/frame_composer.dart';
import '../services/hardware_keys.dart';
import '../services/mic_streamer.dart';
import '../services/prefs.dart';
import '../services/view_geometry.dart';
import '../widgets/key_bar.dart';
import '../widgets/keys_sheet.dart';
import '../widgets/view_sheet.dart';

enum ControlMode { touch, trackpad }

void applyQuality(AgentConnection conn) =>
    conn.setQuality(qualityPresets[QualityChoice.of(internet: conn.viaInternet)]);

/// Full-screen remote view.
///
/// Gestures
/// * Touch mode: tap = click there, drag = drag with the left button,
///   long-press = right click.
/// * Trackpad mode: slide = move the cursor, tap = click at the cursor,
///   long-press then slide = drag.
/// * Both: two-finger slide = scroll, two-finger tap = right click,
///   pinch = zoom the view, three-finger slide = move the zoomed view.
///
/// Zoomed in, only the visible part is sent, in full detail.
class RemoteScreen extends StatefulWidget {
  const RemoteScreen({super.key, required this.conn, required this.reconnect, this.name});
  final AgentConnection conn;

  /// What the user calls this computer.
  final String? name;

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
  Offset _cursor = const Offset(-1, -1);
  ControlMode _mode = Prefs.trackpad ? ControlMode.trackpad : ControlMode.touch;
  bool _hasPicture = false;

  /// Repaints the picture without building the buttons around it again.
  final _repaint = _Signal();

  // fps counter
  int _framesThisSecond = 0;
  final _fps = ValueNotifier(0);
  Timer? _fpsTimer;

  // What part of the picture is where on the screen.
  final _geo = ViewGeometry();
  final _zoomed = ValueNotifier(false);
  Rect? _region; // the part the computer sends; null = all of it
  Timer? _regionTimer;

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
  double _keyboardHeight = 0;
  final _modifiers = StickyModifiers();
  final _keysFocus = FocusNode();
  final _subs = <StreamSubscription<void>>[];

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
      _fps.value = _framesThisSecond;
      _framesThisSecond = 0;
      _pauseWhenForgotten();
    });
    _textCtrl.addListener(_onTextChanged);
    // Sound is on by default, like sitting at the computer, except where it
    // would use mobile data: it takes more than the picture.
    _attach(sound: !conn.viaInternet, view: Prefs.view(conn.device.id));
  }

  // ---------------------------------------------------------------- connection

  /// Starts using [conn].
  void _attach({required bool sound, LastView? view}) {
    final c = conn;
    _region = null;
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
    for (final s in _subs) {
      s.cancel();
    }
    _subs
      ..clear()
      ..add(c.errors.listen(_notice))
      ..add(c.clipboard.listen(_onClipboard));
    _viewChanged();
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
    // The phone's sound system may take seconds to stop: no reason to wait.
    final silent = Future.wait([_mic.dispose(), _sound.dispose()]).catchError((_) => const <void>[]);
    setState(() => _reconnecting = true);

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
    _attach(sound: false, view: view);
    if (_still) return conn.setPaused(true);
    final (mic, sound) = (_mic, _sound);
    await silent;
    if (!mounted || _still || conn != next) return;
    if (_soundWasOn) sound.start();
    if (_micWasOn) mic.start();
  }

  /// Short ones first: most often the network was gone for a moment.
  static final _reconnectDelays = [
    for (final ms in [300, 700, 1000, 2000, 2000, 3000, 3000, 5000, 5000, 8000, 10000, 15000]) Duration(milliseconds: ms),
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
    _regionTimer?.cancel();
    for (final s in _subs) {
      s.cancel();
    }
    Prefs.setView(conn.device.id, (screen: conn.activeMonitor.value, window: conn.activeWindow.value));
    _textCtrl.dispose();
    _textFocus.dispose();
    _keysFocus.dispose();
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
        _onPicture(Offset(f.cursorX, f.cursorY));
        _framesThisSecond++;
      } catch (e) {
        debugPrint('frame decode failed: $e');
        if (!mounted) break;
        applyQuality(c); // asks for a whole picture
      }
      c.ackFrame(f.id);
    }
  }

  void _onPicture(Offset cursor) {
    final image = _composer.image;
    if (image != null) _geo.setPicture(Size(image.width.toDouble(), image.height.toDouble()));
    final moved = cursor != _cursor;
    _cursor = cursor;
    if (moved) {
      _geo.focusOn(cursor);
      // The cursor must not leave the visible part; with touch, the finger is there.
      final mine = DateTime.now().difference(conn.lastInput) < const Duration(seconds: 1);
      if (_mode == ControlMode.trackpad && mine && !_zooming && _geo.follow(cursor)) _viewChanged();
    }
    _repaint.now();
    if (!_hasPicture && image != null) setState(() => _hasPicture = true);
  }

  // ---------------------------------------------------------------- geometry

  /// Screen position → normalized desktop position.
  Offset _toDesktop(Offset p) => _geo.toPicture(p);

  /// After zooming, moving or turning: repaints now, and asks for the part that
  /// is visible once the fingers rest.
  void _viewChanged() {
    _zoomed.value = _geo.zoom > 1.02;
    _repaint.now();
    if (!conn.has('region')) return;
    _regionTimer ??= Timer(const Duration(milliseconds: 150), () {
      _regionTimer = null;
      if (!mounted || conn.isClosed) return;
      final wanted = _geo.region(_region);
      if (wanted == _region) return;
      _region = wanted;
      conn.setRegion(wanted);
    });
  }

  /// Before another screen or window is chosen.
  void _resetView() {
    _geo.reset();
    if (_region != null) conn.setRegion(_region = null);
    _viewChanged();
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
      _geo.focusOn(p);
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
    _zoomAtStart = _geo.zoom;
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
        _geo.zoomTo(_zoomAtStart * d.scale, d.localFocalPoint, d.focalPointDelta);
        _viewChanged();
      } else if (d.pointerCount > 2) {
        _geo.zoomTo(_geo.zoom, d.localFocalPoint, d.focalPointDelta);
        _viewChanged();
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
    final pxPerPoint = deskW / math.max(_geo.rect.width, 1);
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
        if (parts[i].isNotEmpty) _type(parts[i]);
        if (i < parts.length - 1) _pressKey('enter');
      }
    } else if (_sentinel.startsWith(t)) {
      for (var i = 0; i < _sentinel.length - t.length; i++) {
        _pressKey('backspace');
      }
    } else {
      // Keyboard replaced the whole value (e.g. autocorrect); send what we can.
      final trimmed = t.trimLeft();
      if (trimmed.isNotEmpty) _type(trimmed);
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
      _keyboardHeight = 0;
      _modifiers.take();
      _keysFocus.requestFocus();
    }
  }

  /// With Ctrl or another modifier on, the next letter is a shortcut.
  void _type(String text) {
    final modifiers = _modifiers.take();
    if (modifiers.isEmpty) return conn.text(text);
    final first = text.characters.first;
    conn.key({'char': first.toLowerCase()}, modifiers);
    if (text.length > first.length) conn.text(text.substring(first.length));
  }

  void _pressKey(Object key) => conn.key(key, _modifiers.take());

  /// The keyboard was closed with the back button or gesture.
  void _onKeyboardHeight(double height) {
    if (_keyboardOpen && _keyboardHeight > 0 && height == 0) {
      WidgetsBinding.instance.addPostFrameCallback((_) {
        if (mounted && _keyboardOpen) _toggleKeyboard();
      });
    }
    _keyboardHeight = height;
  }

  /// Keys of a keyboard connected to the phone.
  KeyEventResult _onHardwareKey(FocusNode _, KeyEvent e) {
    if (_still || _reconnecting) return KeyEventResult.ignored;
    final k = hardwareKey(e, HardwareKeyboard.instance.logicalKeysPressed);
    if (k == null) return KeyEventResult.ignored;
    k.text != null ? conn.text(k.text!) : conn.key(k.key!, k.modifiers);
    return KeyEventResult.handled;
  }

  // ---------------------------------------------------------------- clipboard

  bool _copying = false;

  void _copyFromComputer() {
    _copying = true;
    conn.getClipboard(copy: true);
  }

  Future<void> _onClipboard(String? text) async {
    if (!_copying || !mounted) return;
    _copying = false;
    if (text == null || text.isEmpty) return _notice('Select some text on the computer first.');
    await Clipboard.setData(ClipboardData(text: text));
    if (!mounted) return;
    final line = text.trim().split('\n').first;
    _notice('Copied: ${line.length > 60 ? '${line.substring(0, 60)}…' : line}');
  }

  Future<void> _pasteToComputer() async {
    final text = (await Clipboard.getData(Clipboard.kTextPlain))?.text;
    if (!mounted) return;
    if (text == null || text.isEmpty) return _notice('There is no text on the phone\'s clipboard.');
    conn.setClipboard(text, paste: true);
  }

  // ---------------------------------------------------------------- watching

  static const _quietSeconds = 15;

  void _toggleWatch() {
    if (conn.watching.value != null) {
      conn.watch(null);
      return _notice('You will not get a message.');
    }
    conn.watch(_quietSeconds);
    _notice('You get a message when nothing has moved here for $_quietSeconds seconds. You can leave now.');
  }

  // ---------------------------------------------------------------- view, sound & mic

  void _notice(String text) {
    if (!mounted) return;
    ScaffoldMessenger.of(context)
      ..hideCurrentSnackBar()
      ..showSnackBar(SnackBar(content: Text(text)));
  }

  void _onWindowClosed() {
    if (!mounted) return;
    _region = null; // the main screen is sent whole
    _resetView();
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
    _notice('Computer sound: $err');
  }

  Future<void> _toggleMic() async {
    HapticFeedback.mediumImpact();
    if (_mic.active.value) {
      await _mic.stop();
      return;
    }
    final err = await _mic.start();
    if (err != null && mounted) _notice(err);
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
      builder: (ctx) => ViewSheet(conn: conn, beforeChange: _resetView),
    );
  }

  Future<void> _showMore() async {
    final action = await showModalBottomSheet<VoidCallback>(
      context: context,
      showDragHandle: true,
      isScrollControlled: true,
      builder: (_) => _MoreSheet(conn: conn, actions: [
        (Icons.keyboard_command_key, 'Keys', null, _showKeys),
        (Icons.content_copy, 'Copy from computer', 'clipboard', _copyFromComputer),
        (Icons.content_paste_go, 'Paste to computer', 'clipboard', _pasteToComputer),
        (Icons.notifications_active_outlined, 'Tell me when it stops', 'watch', _toggleWatch),
        (Icons.tune, 'Quality and data', null, _showDisplay),
        (Icons.pause, 'Pause', null, _pause),
        (Icons.terminal, 'Terminal', 'terminal', () => _leave(GoTo.terminal)),
        (Icons.folder_outlined, 'Files', 'files', () => _leave(GoTo.files)),
        (Icons.power_settings_new, 'Lock, sleep…', 'system', () => _leave(GoTo.power)),
        (Icons.gesture, 'Gestures', null, _showGestures),
      ]),
    );
    if (mounted) action?.call();
  }

  void _leave([GoTo? next]) => Navigator.of(context).pop(next);

  void _showGestures() {
    const all = [
      ('Tap', 'Click (in trackpad mode: where the cursor is)'),
      ('Hold', 'Right click (in trackpad mode: hold and slide to drag)'),
      ('Slide', 'Drag (in trackpad mode: move the cursor)'),
      ('Two-finger tap', 'Right click'),
      ('Two-finger slide', 'Scroll'),
      ('Pinch', 'Zoom; text gets as sharp as on the computer'),
      ('Three-finger slide', 'Move the zoomed picture'),
    ];
    showModalBottomSheet<void>(
      context: context,
      showDragHandle: true,
      isScrollControlled: true,
      builder: (_) => SafeArea(
        child: SingleChildScrollView(
          child: Column(mainAxisSize: MainAxisSize.min, children: [
            for (final (what, does) in all) ListTile(dense: true, title: Text(what), subtitle: Text(does)),
          ]),
        ),
      ),
    );
  }

  // ---------------------------------------------------------------- build

  @override
  Widget build(BuildContext context) {
    final scheme = Theme.of(context).colorScheme;
    final keyboard = MediaQuery.viewInsetsOf(context).bottom;
    _onKeyboardHeight(keyboard);
    return Scaffold(
      backgroundColor: Colors.black,
      // The picture keeps its size; [ViewGeometry] keeps what matters visible.
      resizeToAvoidBottomInset: false,
      body: Listener(
        behavior: HitTestBehavior.translucent,
        onPointerDown: (_) => _lastTouch = DateTime.now(),
        child: Stack(
          children: [
            Positioned.fill(
              child: LayoutBuilder(builder: (context, box) {
                _geo.layout(box.biggest, _keyboardOpen ? keyboard + KeyBar.height : 0);
                WidgetsBinding.instance.addPostFrameCallback((_) {
                  if (mounted) _viewChanged();
                });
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
                    child: Focus(
                      focusNode: _keysFocus,
                      autofocus: true,
                      onKeyEvent: _onHardwareKey,
                      child: RepaintBoundary(
                        child: CustomPaint(size: box.biggest, painter: _DesktopPainter(this, repaint: _repaint)),
                      ),
                    ),
                  ),
                );
              }),
            ),
            if (!_hasPicture && !_reconnecting) const Center(child: CircularProgressIndicator()),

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

            // Hidden together with the toolbar, so nothing is in the way.
            if (_toolbarVisible && !_keyboardOpen)
              Positioned(
                top: MediaQuery.paddingOf(context).top + 8,
                left: 12,
                child: IgnorePointer(child: _StatsChip(name: widget.name ?? conn.device.name, fps: _fps, conn: conn)),
              ),
            Positioned(
              top: MediaQuery.paddingOf(context).top + 8,
              right: 12,
              child: ValueListenableBuilder(
                valueListenable: _zoomed,
                builder: (context, on, _) => on
                    ? IconButton.filledTonal(
                        tooltip: 'Show everything',
                        onPressed: () {
                          _geo.reset();
                          _viewChanged();
                        },
                        icon: const Icon(Icons.zoom_out_map),
                      )
                    : const SizedBox.shrink(),
              ),
            ),

            if (_keyboardOpen)
              Positioned(
                left: 0,
                right: 0,
                bottom: keyboard,
                child: KeyBar(
                  modifiers: _modifiers,
                  modifierKeys: const [('Ctrl', 'ctrl'), ('Alt', 'alt'), ('Shift', 'shift'), ('Win ⌘', 'meta')],
                  keys: _barKeys,
                  onKey: _pressKey,
                  leading: [
                    IconButton(tooltip: 'Close keyboard', onPressed: _toggleKeyboard, icon: const Icon(Icons.keyboard_hide_outlined)),
                  ],
                  trailing: [
                    if (conn.has('clipboard')) ...[
                      IconButton(tooltip: 'Copy from computer', onPressed: _copyFromComputer, icon: const Icon(Icons.content_copy, size: 20)),
                      IconButton(tooltip: 'Paste to computer', onPressed: _pasteToComputer, icon: const Icon(Icons.content_paste_go, size: 20)),
                    ],
                  ],
                ),
              )
            else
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
                            mode: _mode,
                            onKeyboard: _toggleKeyboard,
                            onMode: () {
                              setState(() => _mode =
                                  _mode == ControlMode.touch ? ControlMode.trackpad : ControlMode.touch);
                              Prefs.trackpad = _mode == ControlMode.trackpad;
                              _notice(_mode == ControlMode.trackpad
                                  ? 'Trackpad: slide to move the cursor, tap to click.'
                                  : 'Touch: tap where you want to click.');
                            },
                            onMore: _showMore,
                            onHide: () => setState(() => _toolbarVisible = false),
                            onClose: _leave,
                          )
                        : IconButton.filledTonal(
                            key: const ValueKey('handle'),
                            tooltip: 'Show buttons',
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
              Positioned.fill(child: _PausedCover(forgotten: _forgotten, onResume: _resume, onLeave: _leave)),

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
                          TextButton(onPressed: _leave, child: const Text('Leave')),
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

final _barKeys = [
  barKey('Esc', 'escape'),
  barKey('Tab', 'tab'),
  barKey('←', 'left', repeats: true),
  barKey('↑', 'up', repeats: true),
  barKey('↓', 'down', repeats: true),
  barKey('→', 'right', repeats: true),
  barKey('Del', 'delete', repeats: true),
  barKey('Home', 'home'),
  barKey('End', 'end'),
  barKey('PgUp', 'page_up', repeats: true),
  barKey('PgDn', 'page_down', repeats: true),
  for (var i = 1; i <= 12; i++) barKey('F$i', {'f': i}),
];

class _Signal extends ChangeNotifier {
  void now() => notifyListeners();
}

/// Everything that is not needed all the time.
class _MoreSheet extends StatelessWidget {
  const _MoreSheet({required this.conn, required this.actions});
  final AgentConnection conn;

  /// Icon, label, what the computer must be able to do, action.
  final List<(IconData, String, String?, VoidCallback)> actions;

  @override
  Widget build(BuildContext context) {
    final scheme = Theme.of(context).colorScheme;
    return SafeArea(
      child: SingleChildScrollView(
        padding: const EdgeInsets.fromLTRB(12, 0, 12, 16),
        child: Wrap(
          alignment: WrapAlignment.center,
          children: [
            for (final (icon, label, feature, action) in actions)
              if (feature == null || conn.has(feature))
                SizedBox(
                  width: 104,
                  height: 92,
                  child: InkWell(
                    borderRadius: BorderRadius.circular(16),
                    onTap: () => Navigator.of(context).pop(action),
                    child: ValueListenableBuilder(
                      valueListenable: conn.watching,
                      builder: (context, watching, _) {
                        final on = feature == 'watch' && watching != null;
                        return Column(mainAxisAlignment: MainAxisAlignment.center, children: [
                          Icon(icon, color: on ? scheme.primary : null),
                          const SizedBox(height: 8),
                          Text(
                            on ? 'Watching. Stop' : label,
                            textAlign: TextAlign.center,
                            maxLines: 2,
                            style: Theme.of(context).textTheme.labelMedium,
                          ),
                        ]);
                      },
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
  _DesktopPainter(this.state, {required super.repaint});
  final _RemoteScreenState state;

  static final _smooth = Paint()..filterQuality = FilterQuality.medium;

  @override
  void paint(Canvas canvas, Size size) {
    final view = state._composer.image;
    final rect = state._geo.rect, cursor = state._cursor;
    if (view == null) return;
    canvas.clipRect(Offset.zero & size);
    canvas.drawImageRect(view, Rect.fromLTWH(0, 0, view.width.toDouble(), view.height.toDouble()), rect, _smooth);
    final (detail, part) = (state._composer.detail, state._composer.region);
    if (detail != null && part != null) {
      canvas.drawImageRect(
        detail,
        Rect.fromLTWH(0, 0, detail.width.toDouble(), detail.height.toDouble()),
        Rect.fromLTWH(
          rect.left + part.left * rect.width,
          rect.top + part.top * rect.height,
          part.width * rect.width,
          part.height * rect.height,
        ),
        _smooth,
      );
    }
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
  bool shouldRepaint(_DesktopPainter old) => true;
}

class _StatsChip extends StatelessWidget {
  const _StatsChip({required this.name, required this.fps, required this.conn});
  final String name;
  final ValueListenable<int> fps;
  final AgentConnection conn;

  @override
  Widget build(BuildContext context) {
    return ListenableBuilder(
      listenable: Listenable.merge([conn.latencyMs, conn.traffic, fps, conn.watching]),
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
                  '$name · ${ms ?? '–'} ms · ${fps.value} fps',
                  if (t != null)
                    '↓ ${formatBytes(t.downloaded)}  ↑ ${formatBytes(t.uploaded)}  ·  ${formatBytes(t.bytesPerHour)}/hour',
                  if (conn.watching.value != null) 'Watching: you get a message when it stops',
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
    required this.mode,
    required this.onKeyboard,
    required this.onMode,
    required this.onMore,
    required this.onHide,
    required this.onClose,
  });

  final AgentConnection conn;
  final MicStreamer mic;
  final VoidCallback onMic;
  final DesktopAudioPlayer sound;
  final VoidCallback onSound;
  final VoidCallback onView;
  final ControlMode mode;
  final VoidCallback onKeyboard, onMode, onMore, onHide, onClose;

  @override
  Widget build(BuildContext context) {
    final scheme = Theme.of(context).colorScheme;
    Widget btn(IconData icon, String tip, VoidCallback onTap, {bool active = false}) => IconButton(
          tooltip: tip,
          onPressed: onTap,
          isSelected: active,
          visualDensity: const VisualDensity(horizontal: -2),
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
            btn(Icons.close, 'Disconnect', onClose),
            ValueListenableBuilder(
              valueListenable: conn.activeWindow,
              builder: (context, window, _) => btn(
                window == null ? Icons.desktop_windows_outlined : Icons.web_asset,
                'Choose a program or a screen',
                onView,
                active: window != null,
              ),
            ),
            btn(Icons.keyboard_outlined, 'Keyboard', onKeyboard),
            btn(
              mode == ControlMode.touch ? Icons.touch_app_outlined : Icons.mouse_outlined,
              mode == ControlMode.touch ? 'Touch mode' : 'Trackpad mode',
              onMode,
            ),
            _MicButton(mic: mic, onTap: onMic),
            ValueListenableBuilder(
              valueListenable: sound.active,
              builder: (context, on, _) => btn(
                on ? Icons.volume_up_outlined : Icons.volume_off_outlined,
                on ? 'Mute computer sound' : 'Play computer sound here',
                onSound,
                active: on,
              ),
            ),
            btn(Icons.apps, 'More', onMore),
            btn(Icons.keyboard_arrow_down, 'Hide buttons', onHide),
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
              setState(() => Prefs.setQuality(s.first, internet: internet));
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
