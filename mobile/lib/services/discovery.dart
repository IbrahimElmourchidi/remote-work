import 'dart:async';
import 'dart:io';

import 'package:bonsoir/bonsoir.dart';
import 'package:flutter/foundation.dart';

import '../models/device.dart';

/// Finds agents on the local network (mDNS / Bonjour).
class LanDiscovery extends ChangeNotifier {
  static const serviceType = '_remotework._tcp';

  BonsoirDiscovery? _discovery;
  StreamSubscription? _sub;

  /// Keyed by agent id.
  final Map<String, NearbyAgent> _agents = {};

  /// mDNS service name → agent id, so "lost" events can be mapped back.
  final Map<String, String> _nameToId = {};

  /// Agents already probed via HTTP during this scan.
  final Set<String> _probed = {};

  List<NearbyAgent> get agents => _agents.values.toList();
  NearbyAgent? byId(String id) => _agents[id];

  Future<void> start() async {
    if (_discovery != null) return;
    try {
      final d = BonsoirDiscovery(type: serviceType, printLogs: false);
      _discovery = d;
      await d.initialize();
      _sub = d.eventStream?.listen((event) {
        switch (event) {
          case BonsoirDiscoveryServiceFoundEvent(:final service):
            d.serviceResolver.resolveService(service);
          case BonsoirDiscoveryServiceResolvedEvent(:final service):
          case BonsoirDiscoveryServiceUpdatedEvent(:final service):
            _onResolved(service);
          case BonsoirDiscoveryServiceLostEvent(:final service):
            final id = _nameToId.remove(service.name);
            if (id != null && _agents.remove(id) != null) notifyListeners();
          default:
            break;
        }
      });
      await d.start();
    } catch (e) {
      debugPrint('mDNS discovery unavailable: $e');
      _discovery = null;
    }
  }

  void _onResolved(BonsoirService s) {
    final a = s.attributes;
    final id = a['id'];
    if (id == null || id.isEmpty) return;

    // Prefer literal IPv4 addresses: `.local` names don't resolve everywhere.
    final hosts = <String>{
      ...s.hostAddresses.where(_isIpv4),
      ...(a['ips'] ?? '').split(',').where(_isIpv4),
      ...s.hostAddresses.where((h) => !_isIpv4(h)),
    }.toList();
    if (hosts.isEmpty && s.hostname != null) hosts.add(s.hostname!);
    if (hosts.isEmpty) return;

    _nameToId[s.name] = id;
    _agents[id] = NearbyAgent(
      id: id,
      name: a['name'] ?? s.name,
      os: a['os'] ?? '',
      hosts: hosts,
      port: s.port,
    );
    notifyListeners();
    if (_probed.add(id)) _probe(hosts.first, s.port);
  }

  /// Lets the agent see a request from this phone, which proves to it (and
  /// to the user, in its Status list) that the firewall lets phones in.
  static Future<void> _probe(String host, int port) async {
    final client = HttpClient()..connectionTimeout = const Duration(seconds: 3);
    try {
      final req = await client.getUrl(Uri(scheme: 'http', host: host, port: port, path: '/api/info'));
      final res = await req.close().timeout(const Duration(seconds: 3));
      await res.drain<void>();
    } catch (_) {
      // Unreachable: connecting later shows a helpful error.
    } finally {
      client.close(force: true);
    }
  }

  static bool _isIpv4(String h) {
    final ip = InternetAddress.tryParse(h.trim());
    return ip != null && ip.type == InternetAddressType.IPv4;
  }

  Future<void> restart() async {
    await stop();
    _agents.clear();
    _nameToId.clear();
    _probed.clear();
    notifyListeners();
    await start();
  }

  Future<void> stop() async {
    await _sub?.cancel();
    _sub = null;
    await _discovery?.stop();
    _discovery = null;
  }

  @override
  void dispose() {
    stop();
    super.dispose();
  }
}
