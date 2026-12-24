import 'dart:io';

import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';

/// A file on this phone.
typedef PhoneFile = ({String path, String name});

/// Something another app shared with this one: files, or text.
typedef Shared = ({List<PhoneFile> files, String? text});

/// Files on the phone: choosing, saving and opening them (see `PhoneFiles.kt`).
class PhoneFiles {
  static const _channel = MethodChannel('remote_work/files');

  /// iOS saves downloads to the app's folder in the Files app; the rest is Android only.
  static bool get canPick => Platform.isAndroid;

  /// What was shared with the app and not taken yet.
  static final shared = ValueNotifier<Shared?>(null);

  static void init() {
    _forgetOldDownloads();
    if (!Platform.isAndroid) return;
    _channel.setMethodCallHandler((call) async {
      if (call.method == 'shared') await _takeShared();
    });
    _takeShared();
  }

  /// Those that were not complete when the app was stopped.
  static Future<void> _forgetOldDownloads() async {
    try {
      await for (final f in (await cache('downloads')).list()) {
        await f.delete();
      }
    } catch (_) {} // the system cleans up too
  }

  static Future<void> _takeShared() async {
    try {
      final m = await _channel.invokeMapMethod<String, Object?>('takeShared');
      if (m == null) return;
      shared.value = (files: _files(m['files']), text: m['text'] as String?);
    } on PlatformException catch (e) {
      debugPrint('shared content: $e');
    }
  }

  static List<PhoneFile> _files(Object? list) => [
        for (final f in (list as List? ?? const []).cast<Map<Object?, Object?>>())
          (path: f['path']! as String, name: f['name']! as String),
      ];

  /// Lets the user choose files. They are copies: delete them after use.
  static Future<List<PhoneFile>> pick() async => _files(await _channel.invokeListMethod<Object?>('pick'));

  /// Deletes a copy that is not needed.
  static void discard(PhoneFile f) => File(f.path).delete().ignore();

  /// A folder for things that may get lost.
  static Future<Directory> cache(String name) async {
    final dir = Platform.isAndroid ? (await _channel.invokeMethod<String>('cacheDir'))! : Directory.systemTemp.path;
    return Directory('$dir/$name').create(recursive: true);
  }

  /// Where a download is kept until it is complete.
  static Future<File> partOf(String key) async => File('${(await cache('downloads')).path}/$key.part');

  /// Moves a complete download to the phone's Downloads. Returns what [open] needs.
  static Future<String> keep(File part, String fileName) async {
    final name = fileName.split(RegExp(r'[/\\]')).last; // never another folder
    if (Platform.isAndroid) {
      return (await _channel.invokeMethod<String>('saveToDownloads', {'path': part.path, 'name': name}))!;
    }
    final home = Platform.environment['HOME'];
    final target = File('$home/Documents/$name');
    await part.copy(target.path);
    await part.delete();
    return target.path;
  }

  /// Shows a saved file in the app for its type. False when there is none.
  static Future<bool> open(String saved) async =>
      Platform.isAndroid && (await _channel.invokeMethod<bool>('open', {'uri': saved}) ?? false);
}
