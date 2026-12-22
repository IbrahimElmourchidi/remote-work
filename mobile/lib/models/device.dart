/// A computer the phone has paired with. Persisted in secure storage.
class SavedDevice {
  SavedDevice({
    required this.id,
    required this.name,
    required this.os,
    required this.host,
    required this.port,
    required this.token,
    required this.lastUsed,
  });

  final String id;
  String name;
  String os;

  /// Last LAN address that worked. Refreshed from mDNS when the IP changes.
  String host;
  int port;

  /// Secret issued by the agent at pairing time.
  String token;
  int lastUsed;

  factory SavedDevice.fromJson(Map<String, dynamic> j) => SavedDevice(
        id: j['id'] as String,
        name: j['name'] as String,
        os: j['os'] as String? ?? '',
        host: j['host'] as String,
        port: j['port'] as int,
        token: j['token'] as String,
        lastUsed: j['lastUsed'] as int? ?? 0,
      );

  Map<String, dynamic> toJson() => {
        'id': id,
        'name': name,
        'os': os,
        'host': host,
        'port': port,
        'token': token,
        'lastUsed': lastUsed,
      };
}

/// Identity of an agent, as sent in `paired` / `auth_ok`.
class DeviceInfo {
  const DeviceInfo({required this.id, required this.name, required this.os});

  final String id;
  final String name;
  final String os;

  factory DeviceInfo.fromJson(Map<String, dynamic> j) => DeviceInfo(
        id: j['device_id'] as String,
        name: j['name'] as String,
        os: j['os'] as String? ?? '',
      );
}

class MonitorInfo {
  const MonitorInfo({
    required this.index,
    required this.name,
    required this.width,
    required this.height,
    required this.primary,
  });

  final int index;
  final String name;
  final int width;
  final int height;
  final bool primary;

  factory MonitorInfo.fromJson(Map<String, dynamic> j) => MonitorInfo(
        index: j['index'] as int,
        name: j['name'] as String,
        width: j['width'] as int,
        height: j['height'] as int,
        primary: j['primary'] as bool? ?? false,
      );
}

/// An agent seen on the local network via mDNS.
class NearbyAgent {
  const NearbyAgent({
    required this.id,
    required this.name,
    required this.os,
    required this.hosts,
    required this.port,
  });

  final String id;
  final String name;
  final String os;
  final List<String> hosts;
  final int port;
}
