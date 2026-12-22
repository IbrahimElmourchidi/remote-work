/// Data used by the current connection, counted by the computer at its socket.
/// Directions here are from the phone's point of view.
class Traffic {
  const Traffic({
    required this.downloaded,
    required this.uploaded,
    required this.bytesPerSecond,
    required this.seconds,
  });

  final int downloaded;
  final int uploaded;

  /// Current speed, both directions.
  final int bytesPerSecond;
  final int seconds;

  factory Traffic.fromJson(Map<String, dynamic> j) => Traffic(
        downloaded: j['sent'] as int? ?? 0,
        uploaded: j['received'] as int? ?? 0,
        bytesPerSecond: (j['sent_per_sec'] as int? ?? 0) + (j['received_per_sec'] as int? ?? 0),
        seconds: j['seconds'] as int? ?? 0,
      );

  /// What an hour costs at this connection's average rate.
  int get bytesPerHour => seconds == 0 ? 0 : (downloaded + uploaded) * 3600 ~/ seconds;
}

/// "734 KB", "12.4 MB", "1.32 GB" (decimal units, like data plans).
String formatBytes(int b) {
  if (b < 1000) return '$b B';
  if (b < 1000000) return '${(b / 1e3).toStringAsFixed(0)} KB';
  if (b < 1000000000) return '${(b / 1e6).toStringAsFixed(1)} MB';
  return '${(b / 1e9).toStringAsFixed(2)} GB';
}
