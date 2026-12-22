import 'dart:async';
import 'dart:collection';
import 'dart:io';
import 'dart:typed_data';

import 'package:flutter/foundation.dart';
import 'package:flutter_pcm_sound/flutter_pcm_sound.dart';

import 'agent_connection.dart';

/// Plays the computer's sound on the phone.
///
/// Network audio arrives in bursts, so chunks wait in a small queue and the
/// audio device pulls from it (feed callback). The queue is capped, so
/// latency stays low: when it overflows, the oldest audio is dropped.
class DesktopAudioPlayer {
  DesktopAudioPlayer(this.conn) {
    _formatSub = conn.desktopAudioFormat.listen(_onFormat);
    _pcmSub = conn.desktopAudio.listen(_onPcm);
  }

  final AgentConnection conn;
  late final StreamSubscription<(int, int)> _formatSub;
  late final StreamSubscription<Uint8List> _pcmSub;

  final active = ValueNotifier<bool>(false);

  // Buffer sizes in milliseconds.
  static const _prerollMs = 60; // collect this much before (re)starting
  static const _deviceTargetMs = 100; // keep about this much in the device
  static const _thresholdMs = 50; // ask for more below this
  static const _maxQueueMs = 220; // beyond this, drop the oldest audio

  bool _ready = false;
  int _rate = 48000, _channels = 2;
  final _queue = ListQueue<Uint8List>();
  int _queuedBytes = 0;
  bool _starved = true;

  int get _bytesPerMs => _rate * _channels * 2 ~/ 1000;

  void start() {
    if (active.value) return;
    active.value = true;
    conn.desktopAudioStart();
  }

  Future<void> stop() async {
    if (!active.value) return;
    active.value = false;
    conn.desktopAudioStop();
    await _release();
  }

  Future<void> _onFormat((int, int) format) async {
    if (!active.value) return;
    _rate = format.$1;
    _channels = format.$2;
    await FlutterPcmSound.setup(
      sampleRate: _rate,
      channelCount: _channels,
      // Lets the microphone keep working while sound plays (iOS).
      iosAudioCategory: Platform.isIOS ? IosAudioCategory.playAndRecord : IosAudioCategory.playback,
    );
    await FlutterPcmSound.setFeedThreshold(_rate * _thresholdMs ~/ 1000);
    FlutterPcmSound.setFeedCallback(_onDeviceNeedsMore);
    _queue.clear();
    _queuedBytes = 0;
    _starved = true;
    _ready = true;
  }

  void _onPcm(Uint8List pcm) {
    if (!_ready || !active.value) return;
    _queue.add(pcm);
    _queuedBytes += pcm.length;
    while (_queuedBytes > _maxQueueMs * _bytesPerMs && _queue.isNotEmpty) {
      _queuedBytes -= _queue.removeFirst().length;
    }
    if (_starved && _queuedBytes >= _prerollMs * _bytesPerMs) {
      _starved = false;
      _feed(_deviceTargetMs * _bytesPerMs);
    }
  }

  void _onDeviceNeedsMore(int remainingFrames) {
    if (!_ready) return;
    final remainingBytes = remainingFrames * _channels * 2;
    final want = _deviceTargetMs * _bytesPerMs - remainingBytes;
    _feed(want > 0 ? want : 20 * _bytesPerMs);
  }

  void _feed(int bytes) {
    if (_queue.isEmpty) {
      _starved = true; // the next arriving chunks restart playback
      return;
    }
    final out = BytesBuilder(copy: false);
    while (out.length < bytes && _queue.isNotEmpty) {
      final c = _queue.removeFirst();
      _queuedBytes -= c.length;
      out.add(c);
    }
    // The plugin sends the whole backing buffer, so it must be exactly this data.
    final data = Uint8List.fromList(out.takeBytes());
    FlutterPcmSound.feed(PcmArrayInt16(bytes: ByteData.sublistView(data)));
  }

  Future<void> _release() async {
    _ready = false;
    _queue.clear();
    _queuedBytes = 0;
    FlutterPcmSound.setFeedCallback(null);
    try {
      await FlutterPcmSound.release();
    } catch (_) {}
  }

  Future<void> dispose() async {
    await _formatSub.cancel();
    await _pcmSub.cancel();
    if (active.value) {
      active.value = false;
      await _release();
    }
  }
}
