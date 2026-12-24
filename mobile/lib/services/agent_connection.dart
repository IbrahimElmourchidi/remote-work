import 'dart:async';
import 'dart:convert';
import 'dart:io';
import 'dart:typed_data' show BytesBuilder;
import 'dart:ui' show Rect;

import 'package:device_info_plus/device_info_plus.dart';
import 'package:flutter/foundation.dart';
import 'package:web_socket_channel/io.dart';

import '../models/computer.dart';
import '../models/device.dart';
import '../models/quality.dart';
import '../models/traffic.dart';
import 'computer_client.dart';

/// A part of the picture that changed.
typedef Patch = ({int x, int y, Uint8List image});

/// The area [to] takes the pixels that were [fromDy] lower.
typedef Move = ({Rect to, int fromDy});

/// One video frame from the agent (see `crates/protocol` for the layout):
/// a whole picture, a part of the view in more detail, or what changed in the
/// previous one.
class Frame {
  const Frame(this.id, Uint8List this.image, this.cursorX, this.cursorY, {this.region})
      : patches = const [],
        moves = const [],
        width = 0,
        height = 0;
  const Frame.patch(this.id, this.patches, this.width, this.height, this.cursorX, this.cursorY, {this.moves = const []})
      : image = null,
        region = null;

  final int id;

  /// The whole picture (JPEG or WebP); null for a patch frame.
  final Uint8List? image;

  /// What part of the view [image] shows (0..1); null = all of it.
  final Rect? region;

  /// Applied before the patches.
  final List<Move> moves;

  /// Changed parts; empty when only the cursor moved.
  final List<Patch> patches;

  /// Size of the picture the patches belong to.
  final int width;
  final int height;

  /// Cursor position normalized to the picture; <0 when unknown.
  final double cursorX;
  final double cursorY;
}

/// A message from the computer, e.g. "Task 3 finished".
class AgentNotification {
  const AgentNotification({
    required this.id,
    required this.title,
    required this.body,
    this.tag,
    required this.ts,
    this.ask,
    this.image,
    this.file,
  });

  final int id;
  final String title;
  final String body;
  final String? tag;
  final int ts;

  /// Set when a program on the computer waits for an answer.
  final Ask? ask;

  /// A small JPEG, base64.
  final String? image;

  /// Can be downloaded.
  final RemoteFile? file;

  factory AgentNotification.fromJson(Map<String, dynamic> j) => AgentNotification(
        id: j['id'] as int,
        title: j['title'] as String? ?? '',
        body: j['body'] as String? ?? '',
        tag: j['tag'] as String?,
        ts: j['ts'] as int? ?? 0,
        ask: Ask.fromJson(j['ask'] as Map<String, dynamic>?),
        image: j['image'] as String?,
        file: RemoteFile.fromJson(j['file'] as Map<String, dynamic>?),
      );
}

class AgentAuthException implements Exception {
  AgentAuthException(this.reason);
  final String reason;

  bool get wrongPin => reason == 'wrong_pin';
  bool get unknownToken => reason == 'unknown_token';

  @override
  String toString() => switch (reason) {
        'wrong_pin' => 'Wrong PIN',
        'unknown_token' => 'This computer no longer recognizes this phone. Pair again.',
        'locked' => 'Too many wrong PINs. Wait a few minutes, then try again.',
        'qr_needed' => 'From outside the network, pair by scanning the QR code instead of typing the PIN.',
        _ => 'Authentication failed ($reason)',
      };
}

/// The computer did not answer at an address; the message says what to check.
class AgentUnreachableException implements Exception {
  AgentUnreachableException(this.message, {this.answered = false});
  final String message;

  /// The tunnel service answered that the computer is off. Unlike a phone
  /// without a network, finding this out uses data every time.
  final bool answered;

  @override
  String toString() => message;
}

/// What a connection is for.
enum _Use { remote, tools, listen }

/// A live session with one agent.
class AgentConnection {
  AgentConnection._(this._socket, this.endpoint, {required this.encrypted, this._token})
      : _channel = IOWebSocketChannel(_socket);

  final WebSocket _socket;
  final IOWebSocketChannel _channel;
  final Endpoint endpoint;

  /// Always true over the internet; false with old versions of the program.
  final bool encrypted;
  final String? _token;

  /// Files on this computer.
  FileClient get files =>
      FileClient(endpoint, encrypted: encrypted, tls: device.tls, token: newToken ?? _token ?? '');

  bool has(String feature) => device.features.contains(feature);

  /// Whether this uses mobile data or the ngrok quota.
  bool get viaInternet => endpoint.secure;

  late final DeviceInfo device;

  /// Called when the computer's internet address changes (null = turned off).
  void Function(String? host)? onPublicHost;

  /// Set only when this connection was created by pairing.
  String? newToken;

  final _frames = StreamController<Frame>();
  Stream<Frame> get frames => _frames.stream;

  /// Computer sound: PCM s16le chunks, and the (sampleRate, channels) format.
  final _desktopAudio = StreamController<Uint8List>.broadcast();
  Stream<Uint8List> get desktopAudio => _desktopAudio.stream;
  final _desktopAudioFormat = StreamController<(int, int)>.broadcast();
  Stream<(int, int)> get desktopAudioFormat => _desktopAudioFormat.stream;

  /// Set when the computer can't send its sound.
  final desktopAudioError = ValueNotifier<String?>(null);

  final monitors = ValueNotifier<List<MonitorInfo>>(const []);
  final activeMonitor = ValueNotifier<int>(0);

  /// Open windows, as of the last [listWindows]; null until it is answered.
  final windows = ValueNotifier<List<WindowInfo>?>(null);

  /// The window shown instead of a screen, if any.
  final activeWindow = ValueNotifier<WindowInfo?>(null);

  /// Called when that window was closed; the main screen is shown again.
  void Function()? onWindowClosed;
  final latencyMs = ValueNotifier<int?>(null);

  /// Data used so far; stays null with agents that don't report it.
  final traffic = ValueNotifier<Traffic?>(null);

  final _closed = Completer<void>();
  Future<void> get closed => _closed.future;
  bool get isClosed => _closed.isCompleted;

  /// Something the computer could not do, in words for the user.
  final _errors = StreamController<String>.broadcast();
  Stream<String> get errors => _errors.stream;

  /// Answers to [getClipboard]; null when nothing usable was copied.
  final _clipboard = StreamController<String?>.broadcast();
  Stream<String?> get clipboard => _clipboard.stream;

  final status = ValueNotifier<ComputerStatus?>(null);

  /// What the computer watches for the phone, see [watch].
  final watching = ValueNotifier<String?>(null);

  /// Null until the computer told.
  final terminals = ValueNotifier<List<TerminalInfo>?>(null);
  final _terminalOutput = StreamController<(int, Uint8List)>.broadcast();
  Stream<(int, Uint8List)> get terminalOutput => _terminalOutput.stream;
  final _terminalOpened = StreamController<TerminalInfo>.broadcast();
  Stream<TerminalInfo> get terminalOpened => _terminalOpened.stream;
  final _terminalClosed = StreamController<int>.broadcast();
  Stream<int> get terminalClosed => _terminalClosed.stream;

  /// Questions answered elsewhere, or withdrawn (null).
  final _answered = StreamController<(int, String?)>();
  Stream<(int, String?)> get answered => _answered.stream;

  /// Told once after connecting to listen: all others are closed.
  final _openQuestions = StreamController<Set<int>>();
  Stream<Set<int>> get openQuestions => _openQuestions.stream;

  Timer? _pingTimer;

  /// Messages received on a `listen` connection. They arrive right after
  /// connecting, so they (like [answered] and [openQuestions]) wait for a listener.
  final _notifications = StreamController<AgentNotification>();
  Stream<AgentNotification> get notifications => _notifications.stream;

  void _startPings() {
    _pingTimer?.cancel();
    _pingTimer = Timer.periodic(const Duration(seconds: 2), (_) => _ping());
    _ping();
  }

  /// Nobody is looking: stop video and latency pings so almost no data flows.
  /// When it resumes, only what changed meanwhile is sent.
  void setPaused(bool paused) {
    _send({'t': 'set_streaming', 'video': !paused});
    _socket.pingInterval = Duration(seconds: paused ? 30 : 5);
    if (paused) {
      _pingTimer?.cancel();
      _pingTimer = null;
    } else {
      _startPings();
    }
  }

  /// [key] is the one-time secret from the QR code; it also works over the internet.
  /// [tls] is the certificate's fingerprint from there.
  static Future<AgentConnection> pair(
    Endpoint endpoint, {
    required String pin,
    String? key,
    String? tls,
    Duration lanTimeout = const Duration(seconds: 4),
  }) async {
    return _open(endpoint, {
      't': 'pair',
      'pin': pin.trim(),
      'client_name': await _clientName(),
      'key': ?key,
    }, tls: tls, lanTimeout: lanTimeout);
  }

  /// [tools] = without the screen: terminals, files, status.
  static Future<AgentConnection> auth(
    Endpoint endpoint, {
    required String deviceId,
    required String token,
    String? tls,
    bool tools = false,
    Duration lanTimeout = const Duration(seconds: 4),
  }) =>
      _open(
        endpoint,
        {'t': 'auth', 'token': token, if (tools) 'mode': 'tools'},
        deviceId: deviceId,
        tls: tls,
        lanTimeout: lanTimeout,
        use: tools ? _Use.tools : _Use.remote,
      );

  /// Messages-only connection: no video or sound, only a keep-alive.
  static Future<AgentConnection> listen(
    Endpoint endpoint, {
    required String deviceId,
    required String token,
    required int afterNotification,
    String? tls,
    Duration lanTimeout = const Duration(seconds: 4),
  }) =>
      _open(
        endpoint,
        {'t': 'auth', 'token': token, 'mode': 'notify', 'after_notification': afterNotification},
        deviceId: deviceId,
        tls: tls,
        lanTimeout: lanTimeout,
        use: _Use.listen,
      );

  static AgentUnreachableException _lanUnreachable(Endpoint e) => AgentUnreachableException(
        'Could not reach ${e.host}:${e.port}. Make sure the agent is open on the computer, '
        'and check "Network access" in its Status list.',
      );

  static AgentUnreachableException _otherComputer(Endpoint e) =>
      AgentUnreachableException('${e.host}:${e.port} is not the computer this phone was paired with. If it is, pair again.');

  /// On someone else's Wi-Fi, another device may have the address our computer
  /// has at home. Its certificate tells; until that is known, ask who it is
  /// before sending it the token.
  static Future<Set<String>> _featuresOf(Endpoint e, String? deviceId, Duration timeout) async {
    final client = HttpClient()..connectionTimeout = timeout;
    final Map<String, dynamic> info;
    try {
      final req = await client.getUrl(Uri(scheme: 'http', host: e.host, port: e.port, path: '/api/info')).timeout(timeout);
      final res = await req.close().timeout(timeout);
      info = jsonDecode(await res.transform(utf8.decoder).join().timeout(timeout)) as Map<String, dynamic>;
    } catch (_) {
      throw _lanUnreachable(e);
    } finally {
      client.close(force: true);
    }
    if (deviceId != null && info['device_id'] != deviceId) throw _otherComputer(e);
    return {...?(info['features'] as List?)?.cast<String>()};
  }

  /// ngrok answers with an error code when it can't reach the computer.
  static Future<AgentUnreachableException> _internetUnreachable(Endpoint e) async {
    final client = HttpClient()..connectionTimeout = const Duration(seconds: 5);
    String? code;
    try {
      final req = await client.getUrl(Uri(scheme: 'https', host: e.host, path: '/ws'));
      final res = await req.close().timeout(const Duration(seconds: 5));
      code = res.headers.value('ngrok-error-code');
      await res.drain<void>();
    } catch (_) {
      return AgentUnreachableException(
        e.host.endsWith('.trycloudflare.com')
            ? 'Could not reach the computer. If it was restarted, its internet address changed: '
                'connect once on the same Wi-Fi to get the new one.'
            : 'Could not reach the computer. Check that this phone is online.',
      );
    } finally {
      client.close(force: true);
    }
    return AgentUnreachableException(switch (code) {
      'ERR_NGROK_3200' => 'The computer is off, or "Access from anywhere" is not running on it.',
      'ERR_NGROK_725' || 'ERR_NGROK_727' => 'Your ngrok plan has reached its limit for this month.',
      null => 'The computer did not answer over the internet.',
      _ => 'ngrok could not reach the computer ($code).',
    });
  }

  static Future<AgentConnection> _open(
    Endpoint endpoint,
    Map<String, dynamic> hello, {
    String? deviceId,
    String? tls,
    Duration lanTimeout = const Duration(seconds: 4),
    _Use use = _Use.remote,
  }) async {
    final encrypted =
        endpoint.secure || tls != null || (await _featuresOf(endpoint, deviceId, lanTimeout)).contains('tls');
    final url = Uri(
      scheme: encrypted ? 'wss' : 'ws',
      host: endpoint.host,
      port: endpoint.port,
      path: '/ws',
    );
    final timeout = endpoint.secure ? const Duration(seconds: 10) : lanTimeout;
    String? seen;
    final client = endpoint.secure
        ? (HttpClient()..connectionTimeout = timeout)
        : localClient(tls: tls, onSeen: (f) => seen = f, timeout: timeout);
    final WebSocket socket;
    try {
      socket = await WebSocket.connect('$url', customClient: client).timeout(timeout);
    } catch (e) {
      client.close(force: true);
      if (!endpoint.secure) throw e is HandshakeException ? _otherComputer(endpoint) : _lanUnreachable(endpoint);
      // Asking for the reason costs another request; nobody reads it in the background.
      if (use == _Use.listen) throw AgentUnreachableException('$e', answered: e is WebSocketException);
      throw await _internetUnreachable(endpoint);
    }
    // While listening, a keep-alive a minute is about 10 MB a month.
    socket.pingInterval = switch (use) {
      _Use.remote => const Duration(seconds: 5),
      _Use.tools => Duration(seconds: endpoint.secure ? 15 : 5),
      _Use.listen => Duration(seconds: endpoint.secure ? 60 : 30),
    };

    final conn = AgentConnection._(socket, endpoint, encrypted: encrypted, token: hello['token'] as String?);
    final channel = conn._channel;
    final authDone = Completer<void>();

    channel.stream.listen(
      (msg) {
        if (msg is List<int>) {
          conn._onBinary(msg is Uint8List ? msg : Uint8List.fromList(msg));
        } else if (msg is String) {
          conn._onText(msg, authDone);
        }
      },
      onError: (Object e) {
        if (!authDone.isCompleted) authDone.completeError(e);
        conn._finish();
      },
      onDone: () {
        if (!authDone.isCompleted) {
          authDone.completeError(const SocketException('Connection closed'));
        }
        conn._finish();
      },
      cancelOnError: true,
    );

    channel.sink.add(jsonEncode(hello));
    try {
      await authDone.future.timeout(const Duration(seconds: 8));
      // First contact: whoever is in between would show its own certificate.
      if (seen != null && conn.device.tls != seen) throw _otherComputer(endpoint);
    } catch (_) {
      conn.close();
      rethrow;
    }
    if (use == _Use.remote) conn._startPings();
    return conn;
  }

  void _onText(String raw, Completer<void> authDone) {
    final Map<String, dynamic> m;
    try {
      m = jsonDecode(raw) as Map<String, dynamic>;
    } catch (_) {
      return;
    }
    switch (m['t']) {
      case 'paired':
        if (authDone.isCompleted) return;
        newToken = m['token'] as String;
        device = DeviceInfo.fromJson(m['device'] as Map<String, dynamic>);
        authDone.complete();
      case 'auth_ok':
        if (authDone.isCompleted) return;
        device = DeviceInfo.fromJson(m['device'] as Map<String, dynamic>);
        authDone.complete();
      case 'auth_error':
        if (!authDone.isCompleted) {
          authDone.completeError(AgentAuthException(m['reason'] as String? ?? '?'));
        }
      case 'monitors':
        monitors.value = (m['monitors'] as List)
            .map((e) => MonitorInfo.fromJson(e as Map<String, dynamic>))
            .toList();
        if (!_viewPicked) activeMonitor.value = m['active'] as int? ?? 0;
      case 'windows':
        windows.value =
            (m['windows'] as List).map((e) => WindowInfo.fromJson(e as Map<String, dynamic>)).toList();
      case 'window_closed':
        activeWindow.value = null;
        activeMonitor.value = 0;
        onWindowClosed?.call();
      case 'traffic':
        traffic.value = Traffic.fromJson(m);
      case 'public_address':
        onPublicHost?.call(m['host'] as String?);
      case 'desktop_audio':
        desktopAudioError.value = null;
        _desktopAudioFormat.add((m['sample_rate'] as int, m['channels'] as int));
      case 'desktop_audio_error':
        desktopAudioError.value = m['message'] as String? ?? 'Computer sound unavailable';
      case 'error':
        _errors.add(m['message'] as String? ?? 'That did not work');
      case 'clipboard':
        _clipboard.add(m['text'] as String?);
      case 'status':
        status.value = ComputerStatus.fromJson(m);
      case 'watching':
        watching.value = m['name'] as String?;
      case 'terminals':
        terminals.value =
            (m['terminals'] as List).map((e) => TerminalInfo.fromJson(e as Map<String, dynamic>)).toList();
      case 'terminal_opened':
        _terminalOpened.add(TerminalInfo.fromJson(m['terminal'] as Map<String, dynamic>));
      case 'terminal_closed':
        _terminalClosed.add(m['id'] as int);
      case 'answered':
        _answered.add((m['id'] as int, m['answer'] as String?));
      case 'open_questions':
        _openQuestions.add({...(m['ids'] as List).cast<int>()});
      case 'notification':
        _notifications.add(AgentNotification.fromJson(m));
      case 'pong':
        final ts = m['ts'] as int;
        latencyMs.value = DateTime.now().millisecondsSinceEpoch - ts;
    }
  }

  void _onBinary(Uint8List b) {
    if (b.isNotEmpty && b[0] == 3) {
      if (b.length > 1) _desktopAudio.add(Uint8List.sublistView(b, 1));
      return;
    }
    if (b.length > 5 && b[0] == 7) {
      _terminalOutput.add((ByteData.sublistView(b).getUint32(1, Endian.little), Uint8List.sublistView(b, 5)));
      return;
    }
    final frame = parseFrame(b);
    if (frame != null) _frames.add(frame);
  }

  @visibleForTesting
  static Frame? parseFrame(Uint8List b) {
    try {
      return _parseFrame(b);
    } on RangeError {
      return null; // cut short
    }
  }

  static Frame? _parseFrame(Uint8List b) {
    if (b.isEmpty) return null;
    final bd = ByteData.sublistView(b);
    var at = 1;
    int u16() => bd.getUint16((at += 2) - 2, Endian.little);
    int u32() => bd.getUint32((at += 4) - 4, Endian.little);
    double f32() => bd.getFloat32((at += 4) - 4, Endian.little);

    final id = u32(), cx = f32(), cy = f32();
    switch (b[0]) {
      case 1:
        return Frame(id, Uint8List.sublistView(b, at), cx, cy);
      case 5:
        final region = Rect.fromLTWH(f32(), f32(), f32(), f32());
        return Frame(id, Uint8List.sublistView(b, at), cx, cy, region: region);
      case 4 || 6:
        final width = u16(), height = u16();
        final moves = <Move>[
          if (b[0] == 6)
            for (var n = u16(); n > 0; n--)
              (
                to: Rect.fromLTWH(u16().toDouble(), u16().toDouble(), u16().toDouble(), u16().toDouble()),
                fromDy: u16().toSigned(16),
              ),
        ];
        final patches = <Patch>[];
        for (var n = u16(); n > 0; n--) {
          final x = u16(), y = u16(), length = u32();
          patches.add((x: x, y: y, image: Uint8List.sublistView(b, at, at + length)));
          at += length;
        }
        return Frame.patch(id, patches, width, height, cx, cy, moves: moves);
    }
    return null;
  }

  void _send(Map<String, dynamic> m) {
    if (!isClosed) _channel.sink.add(jsonEncode(m));
  }

  void _ping() => _send({'t': 'ping', 'ts': DateTime.now().millisecondsSinceEpoch});

  void ackFrame(int id) => _send({'t': 'frame_ack', 'frame_id': id});

  /// Value of [activeMonitor] while all screens are shown side by side.
  static const allMonitors = -1;

  /// The computer's list of screens may arrive after the choice was made.
  bool _viewPicked = false;

  void selectMonitor(int index) {
    _viewPicked = true;
    activeWindow.value = null;
    activeMonitor.value = index;
    if (index == allMonitors) {
      _send({'t': 'show_all_monitors'});
    } else {
      _send({'t': 'select_monitor', 'index': index});
    }
  }

  void listWindows() => _send({'t': 'list_windows'});

  /// Shows only this window, which also comes to the front on the computer.
  void selectWindow(WindowInfo window) {
    _viewPicked = true;
    activeWindow.value = window;
    _send({'t': 'select_window', 'id': window.id});
  }

  // ---- microphone ----

  void audioStart(int sampleRate, int channels) =>
      _send({'t': 'audio_start', 'sample_rate': sampleRate, 'channels': channels});

  void audioStop() => _send({'t': 'audio_stop'});

  void desktopAudioStart() => _send({'t': 'desktop_audio_start'});
  void desktopAudioStop() => _send({'t': 'desktop_audio_stop'});

  /// Raw PCM s16le; sent as a binary frame tagged 0x02.
  void sendAudio(Uint8List pcm) {
    if (isClosed) return;
    final msg = Uint8List(pcm.length + 1)
      ..[0] = 2
      ..setRange(1, pcm.length + 1, pcm);
    _channel.sink.add(msg);
  }

  /// Also starts the video, and asks for a whole new picture.
  void setQuality(QualityPreset p) => _send({
        't': 'set_quality',
        'max_width': p.maxWidth,
        'quality': viaInternet ? p.webp : p.jpeg,
        'max_fps': viaInternet ? p.internetFps : 60,
        'patches': true,
        'moves': true,
        'webp': viaInternet,
        'max_bytes_per_sec': viaInternet ? p.bytesPerHour ~/ 3600 : 0,
      });

  /// Send only this part of the view (0..1), in more detail; null = all of it.
  void setRegion(Rect? r) => _send({
        't': 'set_region',
        'region': r == null ? null : {'x': r.left, 'y': r.top, 'w': r.width, 'h': r.height},
      });

  // ---- computer ----

  /// With [copy], what is selected on the computer is copied first. The answer
  /// comes through [clipboard].
  void getClipboard({bool copy = false}) => _send({'t': 'get_clipboard', 'copy': copy});

  void setClipboard(String text, {bool paste = false}) {
    if (paste) lastInput = DateTime.now();
    _send({'t': 'set_clipboard', 'text': text, 'paste': paste});
  }

  void getStatus() => _send({'t': 'get_status'});

  /// [action]: lock | screen_off | sleep | restart | shut_down.
  void system(String action) => _send({'t': 'system', 'action': action});

  /// The computer sends a message once what is shown now stops changing for
  /// this long; null = never mind.
  void watch(int? seconds) => _send({'t': 'watch', 'seconds': seconds});

  void answer(int id, String text) => _send({'t': 'answer', 'id': id, 'text': text});

  // ---- terminals ----

  void listTerminals() => _send({'t': 'list_terminals'});

  /// A new one, or a running one again: what it printed so far follows.
  void openTerminal({int? id, required int cols, required int rows}) =>
      _send({'t': 'open_terminal', 'id': ?id, 'cols': cols, 'rows': rows});

  void resizeTerminal(int id, int cols, int rows) =>
      _send({'t': 'resize_terminal', 'id': id, 'cols': cols, 'rows': rows});

  /// Stop showing it; it keeps running.
  void leaveTerminal(int id) => _send({'t': 'leave_terminal', 'id': id});

  void closeTerminal(int id) => _send({'t': 'close_terminal', 'id': id});

  void writeTerminal(int id, List<int> data) {
    if (isClosed) return;
    _channel.sink.add((BytesBuilder(copy: false)
          ..addByte(7)
          ..add((ByteData(4)..setUint32(0, id, Endian.little)).buffer.asUint8List())
          ..add(data))
        .takeBytes());
  }

  /// When the user last controlled the computer.
  DateTime lastInput = DateTime.now();

  void _input(Map<String, dynamic> event) {
    lastInput = DateTime.now();
    _send({'t': 'input', 'event': event});
  }

  // ---- input helpers ----

  void moveTo(double x, double y) => _input({'t': 'mouse_move', 'x': x, 'y': y});
  void moveBy(int dx, int dy) => _input({'t': 'mouse_move_rel', 'dx': dx, 'dy': dy});

  /// [button]: left | right | middle. [action]: down | up | click.
  void button(String button, String action) =>
      _input({'t': 'mouse_button', 'button': button, 'action': action});

  void scroll(int dx, int dy) => _input({'t': 'scroll', 'dx': dx, 'dy': dy});
  void text(String text) => _input({'t': 'text', 'text': text});

  /// [key] is a protocol `NamedKey`: "enter", "meta", {"f": 5}, {"char": "c"}…
  void key(Object key, [List<String> modifiers = const []]) =>
      _input({'t': 'key', 'key': key, 'modifiers': modifiers});

  void close() {
    _channel.sink.close();
    _finish();
  }

  void _finish() {
    _pingTimer?.cancel();
    if (!_closed.isCompleted) _closed.complete();
    if (!_frames.isClosed) _frames.close();
    if (!_desktopAudio.isClosed) _desktopAudio.close();
    if (!_notifications.isClosed) _notifications.close();
    if (!_desktopAudioFormat.isClosed) _desktopAudioFormat.close();
    for (final c in [_errors, _clipboard, _terminalOutput, _terminalOpened, _terminalClosed, _answered, _openQuestions]) {
      if (!c.isClosed) c.close();
    }
  }

  static Future<String> _clientName() async {
    try {
      final info = DeviceInfoPlugin();
      if (Platform.isAndroid) {
        final a = await info.androidInfo;
        return '${a.manufacturer} ${a.model}'.trim();
      }
      if (Platform.isIOS) return (await info.iosInfo).name;
    } catch (_) {}
    return Platform.operatingSystem;
  }
}
