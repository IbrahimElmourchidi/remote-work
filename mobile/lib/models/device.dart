/// One way to reach an agent: `ws://` on the local network, or `wss://`
/// through its internet address.
typedef Endpoint = ({String host, int port, bool secure});

Endpoint lanEndpoint(String host, int port) => (host: host, port: port, secure: false);
Endpoint internetEndpoint(String host) => (host: host, port: 443, secure: true);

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
    this.publicHost,
  });

  final String id;
  String name;
  String os;

  /// Last LAN address that worked. Refreshed from mDNS when the IP changes.
  String host;
  int port;

  /// Internet address, when remote access is on. Kept up to date by the agent.
  String? publicHost;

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
        publicHost: j['publicHost'] as String?,
      );

  Map<String, dynamic> toJson() => {
        'id': id,
        'name': name,
        'os': os,
        'host': host,
        'port': port,
        'token': token,
        'lastUsed': lastUsed,
        if (publicHost != null) 'publicHost': publicHost,
      };

  /// Where to look for this computer, best first: the address seen on the
  /// local network right now (DHCP may have changed it), the last local
  /// address that worked, then the internet.
  List<Endpoint> endpoints(NearbyAgent? nearby) => <Endpoint>{
        if (nearby != null)
          for (final h in nearby.hosts) lanEndpoint(h, nearby.port),
        lanEndpoint(host, port),
        if (publicHost != null) internetEndpoint(publicHost!),
      }.toList();

  /// Away from home a local address never answers; don't wait long for it
  /// when there is another way in.
  Duration lanTimeout(NearbyAgent? nearby) =>
      nearby == null && publicHost != null ? const Duration(milliseconds: 1500) : const Duration(seconds: 4);
}

/// Identity of an agent, as sent in `paired` / `auth_ok`.
class DeviceInfo {
  const DeviceInfo({required this.id, required this.name, required this.os, this.publicHost});

  final String id;
  final String name;
  final String os;
  final String? publicHost;

  factory DeviceInfo.fromJson(Map<String, dynamic> j) => DeviceInfo(
        id: j['device_id'] as String,
        name: j['name'] as String,
        os: j['os'] as String? ?? '',
        publicHost: j['public_host'] as String?,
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

/// A program window that is open on the computer.
class WindowInfo {
  const WindowInfo({
    required this.id,
    required this.app,
    required this.title,
    required this.width,
    required this.height,
    required this.minimized,
  });

  final int id;
  final String app;
  final String title;
  final int width;
  final int height;
  final bool minimized;

  factory WindowInfo.fromJson(Map<String, dynamic> j) => WindowInfo(
        id: j['id'] as int,
        app: j['app'] as String? ?? '',
        title: j['title'] as String? ?? '',
        width: j['width'] as int? ?? 0,
        height: j['height'] as int? ?? 0,
        minimized: j['minimized'] as bool? ?? false,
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
