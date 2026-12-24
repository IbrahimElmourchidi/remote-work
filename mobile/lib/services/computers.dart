import 'dart:async';
import 'dart:io';

import '../models/device.dart';
import 'agent_connection.dart';
import 'computer_client.dart';
import 'device_store.dart';
import 'discovery.dart';

/// Runs [attempts] in order, but doesn't wait longer than [patience] before it
/// starts the next one too. The first that works wins; the others are given to
/// [discard]. Fails when all failed, or at once when an error is [fatal].
Future<T> firstToWork<T>(
  List<Future<T> Function()> attempts, {
  required Duration patience,
  required void Function(T) discard,
  bool Function(Object error)? fatal,
}) {
  final result = Completer<T>();
  final errors = List<Object?>.filled(attempts.length, null);
  var started = 0, failed = 0;
  Timer? timer;

  void next() {
    timer?.cancel();
    if (result.isCompleted || started == attempts.length) return;
    final i = started++;
    timer = Timer(patience, next);
    attempts[i]().then((value) {
      if (result.isCompleted) return discard(value);
      timer?.cancel();
      result.complete(value);
    }, onError: (Object e) {
      if (result.isCompleted) return;
      errors[i] = e;
      failed++;
      if ((fatal?.call(e) ?? false) || failed == attempts.length) {
        timer?.cancel();
        // The last way in is the one that works from anywhere.
        result.completeError((fatal?.call(e) ?? false) ? e : errors.last!);
      } else {
        next();
      }
    });
  }

  next();
  return result.future;
}

/// Opens connections to saved computers, wherever they can be reached.
class Computers {
  Computers(this.store, this.discovery);

  final DeviceStore store;
  final LanDiscovery discovery;

  /// Also remembers which address worked and what the computer tells about itself.
  Future<AgentConnection> connect(SavedDevice d, {bool tools = false}) async {
    final nearby = discovery.byId(d.id);
    final conn = await firstToWork<AgentConnection>(
      [
        for (final endpoint in d.endpoints(nearby))
          () => AgentConnection.auth(
                endpoint,
                deviceId: d.id,
                token: d.token,
                tls: d.tls,
                tools: tools,
                lanTimeout: d.lanTimeout(nearby),
              ),
      ],
      // The way through the internet costs data, so the network gets a chance.
      patience: const Duration(milliseconds: 700),
      discard: (c) => c.close(),
      fatal: (e) => e is AgentAuthException,
    );
    await remember(d, conn);
    return conn;
  }

  Future<void> remember(SavedDevice d, AgentConnection conn) {
    if (!conn.endpoint.secure) {
      d
        ..host = conn.endpoint.host
        ..port = conn.endpoint.port;
    }
    d
      ..learn(conn.device)
      ..lastUsed = DateTime.now().millisecondsSinceEpoch;
    conn.onPublicHost = (h) => store.setPublicHost(d, h);
    return store.byId(d.id) == null ? store.upsert(d) : store.update(d);
  }

  final _files = <String, FileClient>{};

  /// Does something with the files of a computer. When it can't be reached
  /// where it was last time, all ways to it are tried again.
  Future<T> withFiles<T>(SavedDevice d, Future<T> Function(FileClient files) work) async {
    if (_files[d.id] case final known? when known.token == d.token) {
      try {
        return await work(known);
      } on FileException catch (e) {
        if (!e.lost) rethrow;
        _files.remove(d.id);
      }
    }
    final AgentConnection conn;
    try {
      conn = await connect(d, tools: true);
    } on AgentAuthException catch (e) {
      throw FileException('$e');
    } catch (e) {
      throw FileException('$e', lost: true);
    }
    final files = _files[d.id] = conn.files;
    conn.close();
    return work(files);
  }

  /// Wakes a sleeping computer up. Only works from its own network, and when
  /// its settings allow it.
  static Future<void> wake(SavedDevice d) async {
    final socket = await RawDatagramSocket.bind(InternetAddress.anyIPv4, 0);
    try {
      socket.broadcastEnabled = true;
      final targets = {'255.255.255.255', ?_broadcastOf(d.host)};
      for (var i = 0; i < 3; i++) {
        for (final mac in d.macs) {
          final packet = wakePacket(mac);
          if (packet == null) continue;
          for (final t in targets) {
            socket.send(packet, InternetAddress(t), 9);
          }
        }
        await Future<void>.delayed(const Duration(milliseconds: 150));
      }
    } finally {
      socket.close();
    }
  }

  /// Home networks are practically always /24.
  static String? _broadcastOf(String host) {
    final ip = InternetAddress.tryParse(host);
    if (ip == null || ip.type != InternetAddressType.IPv4) return null;
    return '${host.substring(0, host.lastIndexOf('.'))}.255';
  }

  /// Six times 255, then the address of the network card 16 times.
  static List<int>? wakePacket(String mac) {
    final bytes = [for (final part in mac.split(RegExp('[:-]'))) int.tryParse(part, radix: 16)];
    if (bytes.length != 6 || bytes.any((b) => b == null || b < 0 || b > 255)) return null;
    return [for (var i = 0; i < 6; i++) 255, for (var i = 0; i < 16; i++) ...bytes.cast<int>()];
  }
}
