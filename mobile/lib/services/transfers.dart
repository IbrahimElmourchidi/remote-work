import 'dart:async';
import 'dart:io';

import 'package:flutter/foundation.dart';

import '../models/computer.dart';
import '../models/device.dart';
import 'computer_client.dart';
import 'computers.dart';
import 'phone_files.dart';

enum TransferState { waiting, running, done, failed, cancelled }

/// A file on its way between this phone and a computer.
class Transfer {
  Transfer._(this.device, this.name, {this.from, this.source, this.dir, this.discardSource = false});

  final SavedDevice device;
  final String name;

  /// On the computer; null for an upload.
  final RemoteFile? from;

  /// On this phone; null for a download.
  final File? source;

  /// Where an upload goes; null = Downloads.
  final String? dir;

  /// [source] is a copy nobody needs afterwards.
  final bool discardSource;

  bool get upload => source != null;

  TransferState state = TransferState.waiting;
  int done = 0, total = 0;
  String? error;

  /// Where a download is now, for [PhoneFiles.open].
  String? saved;

  /// Where an upload is now.
  RemoteFile? result;

  /// What there is of a download so far.
  File? _part;
  Cancel _cancel = Cancel();
  var _finished = Completer<bool>();

  /// True when it worked.
  Future<bool> get finished => _finished.future;

  bool get active => state == TransferState.waiting || state == TransferState.running;
  double? get progress => total > 0 ? done / total : null;
}

/// Moves files, also while no screen shows it, and goes on after the
/// connection was lost.
class Transfers extends ChangeNotifier {
  Transfers(this._computers, {this._keep = PhoneFiles.keep, this._partOf = PhoneFiles.partOf});

  final Computers _computers;
  final Future<String> Function(File part, String name) _keep;
  final Future<File> Function(String key) _partOf;
  final _all = <Transfer>[];

  /// Newest first.
  List<Transfer> get all => List.unmodifiable(_all);

  static const _atOnce = 3;
  static const _patience = [1, 2, 5, 10, 20, 30];

  Transfer download(SavedDevice d, RemoteFile file) => _add(Transfer._(d, file.name, from: file)..total = file.size);

  /// With [discard] the file is deleted afterwards.
  Transfer upload(SavedDevice d, PhoneFile file, {String? dir, bool discard = true}) =>
      _add(Transfer._(d, file.name, source: File(file.path), dir: dir, discardSource: discard));

  Transfer _add(Transfer t) {
    _all.insert(0, t);
    _startNext();
    return t;
  }

  void retry(Transfer t) {
    if (t.active) return;
    t
      ..state = TransferState.waiting
      ..error = null
      .._cancel = Cancel()
      .._finished = Completer();
    _startNext();
  }

  void cancel(Transfer t) {
    if (!t.active) return;
    t._cancel();
    if (t.state == TransferState.waiting) _end(t, TransferState.cancelled);
  }

  /// Takes it off the list.
  void remove(Transfer t) {
    cancel(t);
    _all.remove(t);
    _discard(t);
    notifyListeners();
  }

  void clearFinished() {
    for (final t in _all.where((t) => !t.active).toList()) {
      remove(t);
    }
  }

  void _discard(Transfer t) {
    if (t.discardSource) t.source!.delete().ignore();
    if (t._part case final part?) part.delete().ignore();
  }

  void _startNext() {
    final running = _all.where((t) => t.state == TransferState.running).length;
    final waiting = _all.reversed.where((t) => t.state == TransferState.waiting);
    for (final t in waiting.take(_atOnce - running).toList()) {
      t.state = TransferState.running;
      _run(t);
    }
    notifyListeners();
  }

  Future<void> _run(Transfer t) async {
    var attempt = 0;
    while (true) {
      final before = t.done;
      try {
        final ok = await _computers.withFiles(t.device, (files) => _move(t, files));
        return _end(t, ok ? TransferState.done : TransferState.cancelled);
      } on FileException catch (e) {
        if (t._cancel.cancelled) return _end(t, TransferState.cancelled);
        if (t.from != null && t.done > before) attempt = 0; // it gets there bit by bit
        if (!e.lost || attempt == _patience.length) return _end(t, TransferState.failed, e.message);
        await Future<void>.delayed(Duration(seconds: _patience[attempt++]));
        if (t._cancel.cancelled) return _end(t, TransferState.cancelled);
      } catch (e) {
        return _end(t, TransferState.failed, '$e');
      }
    }
  }

  Future<bool> _move(Transfer t, FileClient files) async {
    void onProgress(int done, int total) {
      t.done = done;
      if (total >= 0) t.total = total;
      _changedSoon();
    }

    if (t.source case final source?) {
      t.result = await files.upload(source, t.name, dir: t.dir, onProgress: onProgress, cancel: t._cancel);
      return t.result != null;
    }
    final part = t._part ??= await _partOf('${DateTime.now().microsecondsSinceEpoch}');
    if (!await files.download(t.from!.path, part, onProgress: onProgress, cancel: t._cancel)) return false;
    t.saved = await _keep(part, t.name);
    t._part = null;
    return true;
  }

  void _end(Transfer t, TransferState state, [String? error]) {
    t
      ..state = state
      ..error = error;
    // After a failure both are needed to try again.
    if (state != TransferState.failed) _discardAfter(t, state);
    if (!t._finished.isCompleted) t._finished.complete(state == TransferState.done);
    _startNext();
  }

  void _discardAfter(Transfer t, TransferState state) {
    _discard(t);
    t._part = null;
    if (state == TransferState.cancelled) _all.remove(t);
  }

  Timer? _soon;

  void _changedSoon() => _soon ??= Timer(const Duration(milliseconds: 100), () {
        _soon = null;
        notifyListeners();
      });

  @override
  void dispose() {
    _soon?.cancel();
    super.dispose();
  }
}
