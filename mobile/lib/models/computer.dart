/// What can be opened of a computer. The screens for these return one of them
/// when the user wants to go on there.
enum GoTo { screen, terminal, files, power }

/// How the computer is doing.
class ComputerStatus {
  const ComputerStatus({
    required this.cpu,
    required this.memoryUsed,
    required this.memoryTotal,
    required this.diskFree,
    required this.diskTotal,
    required this.battery,
    required this.charging,
    required this.uptime,
  });

  /// Percent of all cores.
  final double cpu;
  final int memoryUsed, memoryTotal, diskFree, diskTotal;

  /// Percent; null without a battery.
  final double? battery;
  final bool charging;
  final Duration uptime;

  factory ComputerStatus.fromJson(Map<String, dynamic> j) => ComputerStatus(
        cpu: (j['cpu'] as num? ?? 0).toDouble(),
        memoryUsed: j['memory_used'] as int? ?? 0,
        memoryTotal: j['memory_total'] as int? ?? 0,
        diskFree: j['disk_free'] as int? ?? 0,
        diskTotal: j['disk_total'] as int? ?? 0,
        battery: (j['battery'] as num?)?.toDouble(),
        charging: j['charging'] as bool? ?? false,
        uptime: Duration(seconds: j['uptime'] as int? ?? 0),
      );
}

/// A terminal that runs on the computer, also while no phone shows it.
class TerminalInfo {
  const TerminalInfo({required this.id, required this.title, required this.quiet});

  final int id;
  final String title;

  /// Time since it last printed something.
  final Duration quiet;

  factory TerminalInfo.fromJson(Map<String, dynamic> j) => TerminalInfo(
        id: j['id'] as int,
        title: j['title'] as String? ?? '',
        quiet: Duration(seconds: j['quiet'] as int? ?? 0),
      );
}

/// How a question from the computer can be answered.
class Ask {
  const Ask({this.options = const [], this.text = false, this.closed = false, this.answer});

  final List<String> options;

  /// Any other text is fine too.
  final bool text;

  /// Nobody waits for the answer anymore.
  final bool closed;
  final String? answer;

  bool get freeText => text || options.isEmpty;

  Ask close(String? answer) => Ask(options: options, text: text, closed: true, answer: answer ?? this.answer);

  static Ask? fromJson(Map<String, dynamic>? j) => j == null
      ? null
      : Ask(
          options: [...?(j['options'] as List?)?.cast<String>()],
          text: j['text'] as bool? ?? false,
          closed: j['closed'] as bool? ?? false,
          answer: j['answer'] as String?,
        );

  Map<String, dynamic> toJson() => {'options': options, 'text': text, 'closed': closed, 'answer': ?answer};
}

/// A file or folder on the computer.
class RemoteFile {
  const RemoteFile({required this.path, required this.name, required this.size, this.dir = false, this.modified = 0});

  final String path;
  final String name;
  final int size;
  final bool dir;

  /// Unix seconds.
  final int modified;

  static RemoteFile? fromJson(Map<String, dynamic>? j) => j == null
      ? null
      : RemoteFile(path: j['path'] as String, name: j['name'] as String? ?? '', size: j['size'] as int? ?? 0);

  Map<String, dynamic> toJson() => {'path': path, 'name': name, 'size': size};
}

/// The content of a folder on the computer.
class RemoteFolder {
  const RemoteFolder({required this.path, required this.parent, required this.entries, required this.places});

  final String path;
  final String? parent;
  final List<RemoteFile> entries;

  /// Folders worth a shortcut: name and path.
  final List<(String, String)> places;

  factory RemoteFolder.fromJson(Map<String, dynamic> j) {
    final path = j['path'] as String;
    final separator = path.contains(r'\') ? r'\' : '/';
    final base = path.endsWith(separator) ? path : '$path$separator';
    return RemoteFolder(
      path: path,
      parent: j['parent'] as String?,
      entries: [
        for (final e in (j['entries'] as List).cast<Map<String, dynamic>>())
          RemoteFile(
            path: '$base${e['name']}',
            name: e['name'] as String,
            size: e['size'] as int? ?? 0,
            dir: e['dir'] as bool? ?? false,
            modified: e['modified'] as int? ?? 0,
          ),
      ],
      places: [
        for (final p in (j['places'] as List? ?? const []).cast<List<dynamic>>()) (p[0] as String, p[1] as String),
      ],
    );
  }
}
