import 'dart:async';
import 'dart:convert';
import 'dart:io';

import 'package:device_info_plus/device_info_plus.dart';
import 'package:flutter/foundation.dart';
import 'package:web_socket_channel/io.dart';

import '../models/device.dart';

/// One video frame from the agent (see `crates/protocol` for the layout).
class Frame {
  const Frame(this.id, this.jpeg, this.cursorX, this.cursorY);
  final int id;
  final Uint8List jpeg;

  /// Cursor position normalized to the active monitor; <0 when unknown.
  final double cursorX;
  final double cursorY;
}

/// A message from the computer, e.g. "Task 3 finished".
class AgentNotification {
  const AgentNotification({required this.id, required this.title, required this.body, this.tag, required this.ts});

  final int id;
  final String title;
  final String body;
  final String? tag;
  final int ts;

  factory AgentNotification.fromJson(Map<String, dynamic> j) => AgentNotification(
        id: j['id'] as int,
        title: j['title'] as String? ?? '',
        body: j['body'] as String? ?? '',
        tag: j['tag'] as String?,
        ts: j['ts'] as int? ?? 0,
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
        'locked' => 'Too many wrong PINs. Pairing is locked for 5 minutes.',
        _ => 'Authentication failed ($reason)',
      };
}

/// A live remote-control session with one agent.
class AgentConnection {
  AgentConnection._(this._channel, this.host, this.port);

  final IOWebSocketChannel _channel;
  final String host;
  final int port;

  late final DeviceInfo device;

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
  final latencyMs = ValueNotifier<int?>(null);

  final _closed = Completer<void>();
  Future<void> get closed => _closed.future;
  bool get isClosed => _closed.isCompleted;

  Timer? _pingTimer;

  /// Messages received on a `listen` connection.
  final _notifications = StreamController<AgentNotification>.broadcast();
  Stream<AgentNotification> get notifications => _notifications.stream;

  void _startPings() {
    _pingTimer?.cancel();
    _pingTimer = Timer.periodic(const Duration(seconds: 2), (_) => _ping());
    _ping();
  }

  /// App in background: stop video and latency pings so almost no data flows.
  void setBackground(bool background) {
    _send({'t': 'set_streaming', 'video': !background});
    if (background) {
      _pingTimer?.cancel();
      _pingTimer = null;
    } else {
      _startPings();
    }
  }

  static Future<AgentConnection> pair({
    required String host,
    required int port,
    required String pin,
  }) async {
    return _open(host, port, {
      't': 'pair',
      'pin': pin.trim(),
      'client_name': await _clientName(),
    });
  }

  static Future<AgentConnection> auth({
    required String host,
    required int port,
    required String token,
  }) =>
      _open(host, port, {'t': 'auth', 'token': token});

  /// Messages-only connection: no video or sound, keep-alive every 30 s.
  static Future<AgentConnection> listen({
    required String host,
    required int port,
    required String token,
    required int afterNotification,
  }) =>
      _open(
        host,
        port,
        {'t': 'auth', 'token': token, 'mode': 'notify', 'after_notification': afterNotification},
        lightweight: true,
      );

  static Future<AgentConnection> _open(
    String host,
    int port,
    Map<String, dynamic> hello, {
    bool lightweight = false,
  }) async {
    final h = host.contains(':') && !host.startsWith('[') ? '[$host]' : host;
    final channel = IOWebSocketChannel.connect(
      Uri.parse('ws://$h:$port/ws'),
      connectTimeout: const Duration(seconds: 4),
      pingInterval: Duration(seconds: lightweight ? 30 : 5),
    );
    try {
      await channel.ready.timeout(const Duration(seconds: 5));
    } catch (e) {
      channel.sink.close();
      throw SocketException(
        'Could not reach $host:$port. Make sure the agent is open on the computer, '
        'and check "Network access" in its Status list.',
      );
    }

    final conn = AgentConnection._(channel, host, port);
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
    } catch (_) {
      conn.close();
      rethrow;
    }
    if (!lightweight) conn._startPings();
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
        newToken = m['token'] as String;
        device = DeviceInfo.fromJson(m['device'] as Map<String, dynamic>);
        authDone.complete();
      case 'auth_ok':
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
        activeMonitor.value = m['active'] as int? ?? 0;
      case 'desktop_audio':
        desktopAudioError.value = null;
        _desktopAudioFormat.add((m['sample_rate'] as int, m['channels'] as int));
      case 'desktop_audio_error':
        desktopAudioError.value = m['message'] as String? ?? 'Computer sound unavailable';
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
    if (b.length < 13 || b[0] != 1) return;
    final bd = ByteData.sublistView(b);
    _frames.add(Frame(
      bd.getUint32(1, Endian.little),
      Uint8List.sublistView(b, 13),
      bd.getFloat32(5, Endian.little),
      bd.getFloat32(9, Endian.little),
    ));
  }

  void _send(Map<String, dynamic> m) {
    if (!isClosed) _channel.sink.add(jsonEncode(m));
  }

  void _ping() => _send({'t': 'ping', 'ts': DateTime.now().millisecondsSinceEpoch});

  void ackFrame(int id) => _send({'t': 'frame_ack', 'frame_id': id});

  /// Value of [activeMonitor] while all screens are shown side by side.
  static const allMonitors = -1;

  void selectMonitor(int index) {
    activeMonitor.value = index;
    if (index == allMonitors) {
      _send({'t': 'show_all_monitors'});
    } else {
      _send({'t': 'select_monitor', 'index': index});
    }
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

  void setQuality({required int maxWidth, required int quality, required int maxFps}) =>
      _send({'t': 'set_quality', 'max_width': maxWidth, 'quality': quality, 'max_fps': maxFps});

  void _input(Map<String, dynamic> event) => _send({'t': 'input', 'event': event});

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
