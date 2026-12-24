import 'package:flutter_test/flutter_test.dart';
import 'package:remote_work/models/device.dart';
import 'package:remote_work/models/quality.dart';
import 'package:remote_work/models/traffic.dart';
import 'package:remote_work/screens/scan_screen.dart';
import 'package:remote_work/services/message_hub.dart';

SavedDevice device({String? publicHost}) => SavedDevice(
      id: 'abc', name: 'pc', os: 'linux', host: '192.168.1.5', port: 47800, token: 't', lastUsed: 0, publicHost: publicHost);

const nearby = NearbyAgent(id: 'abc', name: 'pc', os: 'linux', hosts: ['192.168.1.9', '192.168.1.5'], port: 47800);

void main() {
  test('tries the local network first, then the internet', () {
    expect(device(publicHost: 'x.ngrok-free.app').endpoints(nearby), [
      lanEndpoint('192.168.1.5', 47800), // worked last time
      lanEndpoint('192.168.1.9', 47800),
      internetEndpoint('x.ngrok-free.app'),
    ]);
    expect(device().endpoints(null), [lanEndpoint('192.168.1.5', 47800)]);
  });

  test('a changed address is found, the old one comes after it', () {
    const moved = NearbyAgent(id: 'abc', name: 'pc', os: 'linux', hosts: ['192.168.1.9'], port: 47800);
    expect(device().endpoints(moved), [lanEndpoint('192.168.1.9', 47800), lanEndpoint('192.168.1.5', 47800)]);
  });

  test('addresses of containers come last, unusable ones not at all', () {
    expect(
      NearbyAgent.usable(['172.17.0.1', '127.0.0.1', '169.254.3.4', 'fe80::1', '100.64.1.2', ' 192.168.1.5', '10.0.0.3', '192.168.1.5', '', 'x.local']),
      ['192.168.1.5', '10.0.0.3', '100.64.1.2', '172.17.0.1'],
    );
  });

  test('saved computers survive a round trip, with and without an internet address', () {
    expect(SavedDevice.fromJson(device(publicHost: 'x.y').toJson()).publicHost, 'x.y');
    expect(SavedDevice.fromJson(device().toJson()).publicHost, isNull);
  });

  test('what a computer tells about itself is kept, but not its name', () {
    final d = device()..name = 'Work';
    d.learn(const DeviceInfo(
      id: 'abc', name: 'pc', os: 'linux', publicHost: 'x.y', features: {'terminal', 'files'}, tls: 'ff', macs: ['aa:bb:cc:dd:ee:ff']));
    final again = SavedDevice.fromJson(d.toJson());
    expect((again.name, again.publicHost, again.tls), ('Work', 'x.y', 'ff'));
    expect(again.features, {'terminal', 'files'});
    expect(again.macs, ['aa:bb:cc:dd:ee:ff']);

    // Another certificate must not replace the known one just like that, and a
    // computer without a network right now keeps its addresses.
    again.learn(const DeviceInfo(id: 'abc', name: 'pc', os: 'linux', tls: '00'));
    expect((again.tls, again.macs.length), ('ff', 1));
    expect(again.features, isEmpty);
  });

  test('reads QR codes from new and old agents', () {
    final c = PairingCode.tryParse('remotework://pair?host=10.0.0.2&port=47800&pin=123456&id=a&key=ff&tls=ab&public=x.ngrok-free.app')!;
    expect((c.host, c.port, c.pin, c.key, c.publicHost), ('10.0.0.2', 47800, '123456', 'ff', 'x.ngrok-free.app'));
    expect(c.tls, 'ab');
    final old = PairingCode.tryParse('remotework://pair?host=10.0.0.2&port=47800&pin=123456&id=a')!;
    expect((old.key, old.tls, old.publicHost), (null, null, null));
    expect(PairingCode.tryParse('https://example.com'), isNull);
  });

  test('data usage from the phone side', () {
    final t = Traffic.fromJson({'sent': 9000000, 'received': 1000000, 'sent_per_sec': 5, 'received_per_sec': 2, 'seconds': 60});
    expect((t.downloaded, t.uploaded, t.bytesPerSecond), (9000000, 1000000, 7));
    expect(formatBytes(t.bytesPerHour), '600.0 MB');
    expect(formatBytes(1320000000), '1.32 GB');
  });

  test('over the internet the data-saving quality is the default', () {
    expect(qualityPresets[QualityChoice.of(internet: true)].bytesPerHour, 100000000);
    expect(qualityPresets[QualityChoice.of(internet: false)].name, 'Balanced');
    QualityChoice.set(3, internet: false);
    expect(QualityChoice.of(internet: true), 0, reason: 'each kind of connection has its own choice');
    QualityChoice.set(2, internet: false);
  });

  test('a computer that is off is not asked every minute', () {
    var attempts = 0;
    for (var t = Duration.zero; t < const Duration(days: 1); attempts++) {
      t += retryDelay(attempts, computerOff: true);
    }
    expect(attempts, lessThan(160)); // 4,800 of the 20,000 requests ngrok allows in a month
    expect(retryDelay(0, computerOff: false).inSeconds, 3);
    expect(retryDelay(1000, computerOff: false).inSeconds, 60, reason: 'no network: costs nothing');
  });
}
