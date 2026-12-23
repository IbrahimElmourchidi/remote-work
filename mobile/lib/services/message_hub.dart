import 'dart:async';
import 'dart:convert';
import 'dart:math' as math;

import 'package:flutter/foundation.dart';
import 'package:shared_preferences/shared_preferences.dart';

import '../models/device.dart';
import 'agent_connection.dart';
import 'device_store.dart';
import 'discovery.dart';
import 'notifier.dart';

enum LinkState { offline, connecting, listening, unpaired }

/// A received message, kept for the in-app list.
class HubMessage {
  const HubMessage({
    required this.deviceId,
    required this.deviceName,
    required this.id,
    required this.title,
    required this.body,
    required this.ts,
  });

  final String deviceId;
  final String deviceName;
  final int id;
  final String title;
  final String body;
  final int ts;

  Map<String, dynamic> toJson() =>
      {'d': deviceId, 'n': deviceName, 'id': id, 't': title, 'b': body, 'ts': ts};

  factory HubMessage.fromJson(Map<String, dynamic> j) => HubMessage(
        deviceId: j['d'] as String,
        deviceName: j['n'] as String? ?? '',
        id: j['id'] as int,
        title: j['t'] as String? ?? '',
        body: j['b'] as String? ?? '',
        ts: j['ts'] as int? ?? 0,
      );
}

/// Keeps a lightweight "messages only" connection to every saved computer,
/// reconnecting on its own, and turns messages into notifications.
class MessageHub extends ChangeNotifier {
  MessageHub(this.store, this.discovery);

  final DeviceStore store;
  final LanDiscovery discovery;
  late final SharedPreferences _prefs;

  final Map<String, _Link> _links = {};
  final List<HubMessage> _messages = [];
  List<HubMessage> get messages => List.unmodifiable(_messages);

  bool _background = true;

  /// Keep listening when the app is in the background (Android foreground service).
  bool get background => _background;

  static const _maxMessages = 100;

  Future<void> init() async {
    _prefs = await SharedPreferences.getInstance();
    _background = _prefs.getBool('background_messages') ?? true;
    try {
      final raw = _prefs.getString('messages');
      if (raw != null) {
        _messages.addAll((jsonDecode(raw) as List).map((e) => HubMessage.fromJson(e as Map<String, dynamic>)));
      }
    } catch (_) {}
    store.addListener(_sync);
    discovery.addListener(_onDiscovery);
    _sync();
  }

  LinkState stateOf(String deviceId) => _links[deviceId]?.state ?? LinkState.offline;

  /// Whether the listening connection goes through the internet.
  bool viaInternet(String deviceId) => _links[deviceId]?._conn?.endpoint.secure ?? false;

  Future<void> setBackground(bool on) async {
    _background = on;
    await _prefs.setBool('background_messages', on);
    if (on) await BackgroundKeeper.askBatteryExemption();
    _updateKeeper();
    notifyListeners();
  }

  Future<void> clearMessages() async {
    _messages.clear();
    await _prefs.remove('messages');
    notifyListeners();
  }

  /// Starts / stops links to match the saved devices.
  void _sync() {
    final devices = {for (final d in store.devices) d.id: d};
    for (final id in _links.keys.toList()) {
      final d = devices[id];
      if (d == null || d.token != _links[id]!.device.token) {
        _links.remove(id)!.stop();
      }
    }
    for (final d in devices.values) {
      _links.putIfAbsent(d.id, () => _Link(this, d)..start());
    }
    _updateKeeper();
    notifyListeners();
  }

  /// The app was opened: whoever looks at it expects the current state.
  void retryNow() {
    for (final link in _links.values) {
      if (link.state == LinkState.offline) link.retryNow();
    }
  }

  /// A computer just appeared on the LAN: retry right away instead of waiting.
  void _onDiscovery() {
    for (final link in _links.values) {
      if (link.state == LinkState.offline && discovery.byId(link.device.id) != null) {
        link.retryNow();
      }
    }
  }

  int _lastId(String deviceId) => _prefs.getInt('last_msg_$deviceId') ?? 0;

  void _onMessage(SavedDevice d, AgentNotification n) {
    if (n.id <= _lastId(d.id)) return; // already shown (replayed after reconnect)
    _prefs.setInt('last_msg_${d.id}', n.id);
    _messages.insert(
      0,
      HubMessage(deviceId: d.id, deviceName: d.name, id: n.id, title: n.title, body: n.body, ts: n.ts),
    );
    if (_messages.length > _maxMessages) _messages.removeRange(_maxMessages, _messages.length);
    _prefs.setString('messages', jsonEncode(_messages.map((m) => m.toJson()).toList()));
    Notifier.show(d, n);
    notifyListeners();
  }

  void _linkChanged() {
    _updateKeeper();
    notifyListeners();
  }

  void _updateKeeper() {
    if (!_background || _links.isEmpty) {
      BackgroundKeeper.stop();
      return;
    }
    final listening = _links.values.where((l) => l.state == LinkState.listening).map((l) => l.device.name).toList();
    final text = listening.isEmpty
        ? 'Waiting for your computer…'
        : listening.length == 1
            ? 'Listening for messages from ${listening.first}'
            : 'Listening for messages from ${listening.length} computers';
    BackgroundKeeper.show(text);
  }

  @override
  void dispose() {
    store.removeListener(_sync);
    discovery.removeListener(_onDiscovery);
    for (final l in _links.values) {
      l.stop();
    }
    super.dispose();
  }
}

/// How long to wait after failed attempt number [attempt] (from 0).
///
/// Without a network, trying costs no data, so the phone is back within a
/// minute of having one: 3 s, 6 s, 12 s … 60 s. When the tunnel service says the
/// computer is off, every attempt uses about 10 KB and one of ngrok's 20,000
/// free requests a month: 15 s, 30 s, 1 min … 10 min.
Duration retryDelay(int attempt, {required bool computerOff}) {
  final factor = 1 << math.min(attempt, 10);
  return Duration(seconds: computerOff ? math.min(600, 15 * factor) : math.min(60, 3 * factor));
}

class _Link {
  _Link(this.hub, this.device);

  final MessageHub hub;
  final SavedDevice device;
  LinkState state = LinkState.offline;

  AgentConnection? _conn;
  StreamSubscription<AgentNotification>? _sub;
  Timer? _retry;
  int _attempt = 0;
  bool _stopped = false;
  bool _connecting = false;

  void start() => _connect();

  void retryNow() {
    if (_connecting || _stopped) return;
    _retry?.cancel();
    _attempt = 0;
    _connect();
  }

  void _set(LinkState s) {
    if (state == s) return;
    state = s;
    hub._linkChanged();
  }

  Future<void> _connect() async {
    if (_stopped || _connecting) return;
    _connecting = true;
    _set(LinkState.connecting);

    final nearby = hub.discovery.byId(device.id);
    AgentConnection? conn;
    var computerOff = false;
    for (final endpoint in device.endpoints(nearby)) {
      try {
        conn = await AgentConnection.listen(
          endpoint,
          deviceId: device.id,
          token: device.token,
          afterNotification: hub._lastId(device.id),
          lanTimeout: device.lanTimeout(nearby),
        );
        break;
      } on AgentAuthException catch (e) {
        if (e.unknownToken) {
          _connecting = false;
          _set(LinkState.unpaired);
          return; // needs pairing again; don't hammer the computer
        }
      } on AgentUnreachableException catch (e) {
        computerOff |= e.answered;
      } catch (_) {}
    }
    _connecting = false;
    if (_stopped) {
      conn?.close();
      return;
    }
    if (conn == null) {
      _set(LinkState.offline);
      _scheduleRetry(retryDelay(_attempt++, computerOff: computerOff));
      return;
    }

    _attempt = 0;
    _conn = conn;
    _sub = conn.notifications.listen((n) => hub._onMessage(device, n));
    conn.onPublicHost = (h) => hub.store.setPublicHost(device, h);
    hub.store.setPublicHost(device, conn.device.publicHost);
    _set(LinkState.listening);
    conn.closed.then((_) {
      _sub?.cancel();
      _conn = null;
      if (_stopped) return;
      _set(LinkState.offline);
      _scheduleRetry(const Duration(seconds: 2));
    });
  }

  void _scheduleRetry(Duration delay) {
    _retry?.cancel();
    _retry = Timer(delay, _connect);
  }

  void stop() {
    _stopped = true;
    _retry?.cancel();
    _sub?.cancel();
    _conn?.close();
  }
}
