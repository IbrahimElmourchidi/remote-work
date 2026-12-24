/// How the computer should send its picture.
class QualityPreset {
  const QualityPreset(
    this.name,
    this.hint, {
    required this.maxWidth,
    required this.jpeg,
    required this.webp,
    required this.internetFps,
    this.bytesPerHour = 0,
  });

  final String name;
  final String hint;

  /// Wider screens are sent smaller. Not less than most screens have: text that
  /// scrolls costs a fifth of the data when it doesn't have to be resized.
  final int maxWidth;

  /// Quality on the local network, where JPEG is quicker to make and data is free.
  final int jpeg;

  /// Quality over the internet, where WebP halves the data.
  final int webp;
  final int internetFps;

  /// The computer keeps the pictures under this; 0 = no limit.
  final int bytesPerHour;
}

const qualityPresets = [
  QualityPreset('Saver', 'At most 100 MB an hour, however much moves on the screen',
      maxWidth: 1920, jpeg: 45, webp: 30, internetFps: 5, bytesPerHour: 100000000),
  QualityPreset('Fast', 'At most 400 MB an hour', maxWidth: 2560, jpeg: 50, webp: 45, internetFps: 10, bytesPerHour: 400000000),
  QualityPreset('Balanced', 'Clear text, no data limit', maxWidth: 2560, jpeg: 70, webp: 60, internetFps: 15),
  QualityPreset('Sharp', 'Best on Wi-Fi, no data limit', maxWidth: 3840, jpeg: 82, webp: 80, internetFps: 30),
];

/// The choice for each kind of connection. Away from home it starts with the one
/// that saves the most data.
class QualityChoice {
  static int _local = 2;
  static int _internet = 0;

  static int of({required bool internet}) => internet ? _internet : _local;
  static void set(int index, {required bool internet}) => internet ? _internet = index : _local = index;
}
