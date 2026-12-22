import 'dart:async';

import 'package:flutter/foundation.dart';
import 'package:record/record.dart';

import 'agent_connection.dart';

/// Streams the phone microphone to the agent as raw PCM (s16le, mono).
class MicStreamer {
  MicStreamer(this.conn);

  static const sampleRate = 48000;
  static const channels = 1;

  final AgentConnection conn;
  final _recorder = AudioRecorder();
  StreamSubscription<Uint8List>? _sub;

  /// Peak level of the latest chunk, 0–1 (for the UI meter).
  final level = ValueNotifier<double>(0);
  final active = ValueNotifier<bool>(false);

  /// A PCM chunk may end mid-sample; the odd byte is carried to the next one.
  int? _carry;

  /// Returns an error message, or null on success.
  Future<String?> start() async {
    if (active.value) return null;
    if (!await _recorder.hasPermission()) {
      return 'Microphone permission is needed. Allow it in the phone settings.';
    }
    try {
      final stream = await _recorder.startStream(const RecordConfig(
        encoder: AudioEncoder.pcm16bits,
        sampleRate: sampleRate,
        numChannels: channels,
        autoGain: true,
        noiseSuppress: true,
        echoCancel: true,
      ));
      _carry = null;
      conn.audioStart(sampleRate, channels);
      _sub = stream.listen(_onChunk, onError: (Object e) => debugPrint('mic error: $e'));
      active.value = true;
      return null;
    } catch (e) {
      return 'Could not start the microphone: $e';
    }
  }

  void _onChunk(Uint8List chunk) {
    var data = chunk;
    if (_carry != null) {
      data = Uint8List(chunk.length + 1)
        ..[0] = _carry!
        ..setRange(1, chunk.length + 1, chunk);
      _carry = null;
    }
    if (data.length.isOdd) {
      _carry = data.last;
      data = Uint8List.sublistView(data, 0, data.length - 1);
    }
    if (data.isEmpty) return;
    conn.sendAudio(data);

    final bd = ByteData.sublistView(data);
    var peak = 0;
    for (var i = 0; i + 1 < data.length; i += 2) {
      final v = bd.getInt16(i, Endian.little).abs();
      if (v > peak) peak = v;
    }
    level.value = peak / 32768.0;
  }

  Future<void> stop() async {
    if (!active.value) return;
    active.value = false;
    await _sub?.cancel();
    _sub = null;
    try {
      await _recorder.stop();
    } catch (_) {}
    conn.audioStop();
    level.value = 0;
  }

  Future<void> dispose() async {
    await stop();
    await _recorder.dispose();
  }
}
