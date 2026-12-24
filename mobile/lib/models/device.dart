import 'dart:io';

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
    this.tls,
    this.macs = const [],
    this.features = const {},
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

  /// Fingerprint of its certificate: on the local network only a computer that
  /// can prove it has this one is talked to. Null until it is known.
  String? tls;

  /// Network card addresses, to wake it up.
  List<String> macs;

  /// What the program on it can do.
  Set<String> features;

  factory SavedDevice.fromJson(Map<String, dynamic> j) => SavedDevice(
        id: j['id'] as String,
        name: j['name'] as String,
        os: j['os'] as String? ?? '',
        host: j['host'] as String,
        port: j['port'] as int,
        token: j['token'] as String,
        lastUsed: j['lastUsed'] as int? ?? 0,
        publicHost: j['publicHost'] as String?,
        tls: j['tls'] as String?,
        macs: [...?(j['macs'] as List?)?.cast<String>()],
        features: {...?(j['features'] as List?)?.cast<String>()},
      );

  Map<String, dynamic> toJson() => {
        'id': id,
        'name': name,
        'os': os,
        'host': host,
        'port': port,
        'token': token,
        'lastUsed': lastUsed,
        'publicHost': ?publicHost,
        'tls': ?tls,
        if (macs.isNotEmpty) 'macs': macs,
        if (features.isNotEmpty) 'features': features.toList(),
      };

  /// Takes over what the computer tells about itself. The name stays: it may
  /// have been changed here.
  void learn(DeviceInfo info) {
    os = info.os;
    publicHost = info.publicHost;
    tls ??= info.tls;
    if (info.macs.isNotEmpty) macs = info.macs;
    features = info.features;
  }

  /// Where to look for this computer, best first: the address that worked last
  /// time if it is still in use, the ones seen on the local network right now
  /// (DHCP may have changed it), then the internet.
  List<Endpoint> endpoints(NearbyAgent? nearby) => <Endpoint>{
        if (nearby != null && nearby.port == port && nearby.hosts.contains(host)) lanEndpoint(host, port),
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
  const DeviceInfo({
    required this.id,
    required this.name,
    required this.os,
    this.publicHost,
    this.features = const {},
    this.tls,
    this.macs = const [],
  });

  final String id;
  final String name;
  final String os;
  final String? publicHost;

  /// Empty with old versions of the program.
  final Set<String> features;
  final String? tls;
  final List<String> macs;

  factory DeviceInfo.fromJson(Map<String, dynamic> j) => DeviceInfo(
        id: j['device_id'] as String,
        name: j['name'] as String,
        os: j['os'] as String? ?? '',
        publicHost: j['public_host'] as String?,
        features: {...?(j['features'] as List?)?.cast<String>()},
        tls: j['tls'] as String?,
        macs: [...?(j['macs'] as List?)?.cast<String>()],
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

  Map<String, dynamic> toJson() =>
      {'id': id, 'app': app, 'title': title, 'width': width, 'height': height, 'minimized': minimized};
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

  /// Best first.
  final List<String> hosts;
  final int port;

  /// The addresses among [found] that may lead to a computer, the likely ones
  /// first. A computer with Docker announces dozens that lead nowhere, and each
  /// would cost time to try. IPv6 is left out: computers only answer on IPv4.
  static List<String> usable(Iterable<String> found) {
    final likely = <String>{}, others = <String>{}, containers = <String>{};
    for (final h in found) {
      final ip = InternetAddress.tryParse(h.trim());
      if (ip == null || ip.type != InternetAddressType.IPv4 || ip.isLoopback || ip.isLinkLocal) continue;
      final [a, b, ...] = ip.rawAddress;
      (switch ((a, b)) {
        (192, 168) || (10, _) => likely,
        (172, >= 16 && < 32) => containers, // or a real network, but rarely
        _ => others,
      })
          .add(ip.address);
    }
    return [...likely, ...others, ...containers];
  }
}
