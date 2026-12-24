import 'dart:convert';

import 'package:shared_preferences/shared_preferences.dart';

import '../models/device.dart';
import '../models/quality.dart';

/// What a computer showed last.
typedef LastView = ({int screen, WindowInfo? window});

/// Choices the app remembers.
class Prefs {
  static SharedPreferences? _store;

  /// Without it (in tests) everything works but nothing is remembered.
  static Future<void> load() async {
    final s = _store = await SharedPreferences.getInstance();
    for (final internet in [true, false]) {
      final i = s.getInt(_quality(internet));
      if (i != null && i >= 0 && i < qualityPresets.length) QualityChoice.set(i, internet: internet);
    }
  }

  static String _quality(bool internet) => internet ? 'quality_internet' : 'quality_local';

  static void setQuality(int index, {required bool internet}) {
    QualityChoice.set(index, internet: internet);
    _store?.setInt(_quality(internet), index);
  }

  static bool get trackpad => _store?.getBool('trackpad') ?? false;
  static set trackpad(bool on) => _store?.setBool('trackpad', on);

  static double get terminalFontSize => _store?.getDouble('terminal_font') ?? 13;
  static set terminalFontSize(double size) => _store?.setDouble('terminal_font', size);

  /// Commands for the terminal that are one tap away.
  static List<String> get commands => _store?.getStringList('commands') ?? const [];
  static set commands(List<String> all) => _store?.setStringList('commands', all);

  static bool get hiddenFiles => _store?.getBool('hidden_files') ?? false;
  static set hiddenFiles(bool on) => _store?.setBool('hidden_files', on);

  static bool get newestFirst => _store?.getBool('newest_first') ?? false;
  static set newestFirst(bool on) => _store?.setBool('newest_first', on);

  /// Folder on the computer that was open last.
  static String? folder(String deviceId) => _store?.getString('folder_$deviceId');
  static void setFolder(String deviceId, String path) => _store?.setString('folder_$deviceId', path);

  static final _views = <String, LastView>{};

  static LastView? view(String deviceId) {
    if (_views[deviceId] case final v?) return v;
    try {
      final j = jsonDecode(_store?.getString('view_$deviceId') ?? 'null') as Map<String, dynamic>?;
      if (j == null) return null;
      final window = j['window'] as Map<String, dynamic>?;
      return (screen: j['screen'] as int, window: window == null ? null : WindowInfo.fromJson(window));
    } catch (_) {
      return null;
    }
  }

  static void setView(String deviceId, LastView v) {
    _views[deviceId] = v;
    _store?.setString('view_$deviceId', jsonEncode({'screen': v.screen, 'window': v.window?.toJson()}));
  }
}
