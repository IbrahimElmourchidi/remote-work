import 'dart:convert';

import 'package:flutter/foundation.dart';
import 'package:flutter_secure_storage/flutter_secure_storage.dart';

import '../models/device.dart';

/// Saved computers, kept in the Keychain / Android Keystore because each
/// entry holds the token that unlocks remote control of that computer.
class DeviceStore extends ChangeNotifier {
  static const _key = 'saved_devices_v1';
  final _storage = const FlutterSecureStorage();

  List<SavedDevice> _devices = [];
  List<SavedDevice> get devices => List.unmodifiable(_devices);

  Future<void> load() async {
    final raw = await _storage.read(key: _key);
    if (raw != null) {
      try {
        _devices = (jsonDecode(raw) as List)
            .map((e) => SavedDevice.fromJson(e as Map<String, dynamic>))
            .toList();
      } catch (_) {
        _devices = [];
      }
    }
    _sort();
    notifyListeners();
  }

  SavedDevice? byId(String id) {
    for (final d in _devices) {
      if (d.id == id) return d;
    }
    return null;
  }

  /// Inserts or replaces the device with the same id.
  Future<void> upsert(SavedDevice device) async {
    _devices.removeWhere((d) => d.id == device.id);
    _devices.add(device);
    await _persist();
  }

  Future<void> remove(String id) async {
    _devices.removeWhere((d) => d.id == id);
    await _persist();
  }

  Future<void> update(SavedDevice device) => _persist();

  Future<void> setPublicHost(SavedDevice device, String? host) async {
    if (device.publicHost == host) return;
    device.publicHost = host;
    await _persist();
  }

  /// Saves what the computer tells about itself, if that is news.
  Future<void> learn(SavedDevice device, DeviceInfo info) async {
    final before = jsonEncode(device.toJson());
    device.learn(info);
    if (jsonEncode(device.toJson()) != before) await _persist();
  }

  Future<void> _persist() async {
    _sort();
    await _storage.write(
      key: _key,
      value: jsonEncode(_devices.map((d) => d.toJson()).toList()),
    );
    notifyListeners();
  }

  void _sort() => _devices.sort((a, b) => b.lastUsed.compareTo(a.lastUsed));
}
