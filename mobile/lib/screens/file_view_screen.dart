import 'dart:convert';
import 'dart:io';

import 'package:material_ui/material_ui.dart';

import '../models/computer.dart';
import '../models/traffic.dart';
import '../services/computer_client.dart';
import '../services/phone_files.dart';

String extensionOf(String name) {
  final dot = name.lastIndexOf('.');
  return dot < 0 ? '' : name.substring(dot + 1).toLowerCase();
}

const _pictures = {'png', 'jpg', 'jpeg', 'gif', 'webp', 'bmp'};

const _texts = {
  'txt', 'md', 'log', 'json', 'yaml', 'yml', 'toml', 'xml', 'csv', 'ini', 'conf', 'cfg', 'env', 'lock', 'diff', 'patch', //
  'sh', 'bash', 'zsh', 'fish', 'ps1', 'bat', 'py', 'rs', 'dart', 'js', 'mjs', 'ts', 'tsx', 'jsx', 'html', 'css', 'scss', //
  'kt', 'kts', 'java', 'swift', 'go', 'c', 'h', 'cpp', 'hpp', 'cc', 'cs', 'rb', 'php', 'lua', 'sql', 'gradle', 'vue', //
  'properties', 'service', 'desktop', 'srt', 'tex', 'svelte', 'graphql', 'proto', 'cmake', 'nix', //
};

const _textNames = {'makefile', 'dockerfile', 'readme', 'license', 'changelog', '.gitignore', '.bashrc', '.zshrc', '.profile'};

/// More than this is slow to show, and nobody reads it on a phone.
const _mostText = 1 << 20, _mostPicture = 40 << 20;

bool _isPicture(RemoteFile f) => _pictures.contains(extensionOf(f.name));

bool canShowAsText(RemoteFile f) =>
    f.size <= _mostText && (_texts.contains(extensionOf(f.name)) || _textNames.contains(f.name.toLowerCase()));

/// Whether [FileViewScreen] can show it.
bool canShow(RemoteFile f) => !f.dir && (_isPicture(f) && f.size <= _mostPicture || canShowAsText(f));

typedef LoadFile = Future<bool> Function(File target, void Function(int done, int total) onProgress, Cancel cancel);

/// A picture or a text from the computer, without keeping it.
class FileViewScreen extends StatefulWidget {
  const FileViewScreen({super.key, required this.file, required this.load, required this.onDownload});

  final RemoteFile file;
  final LoadFile load;
  final VoidCallback onDownload;

  @override
  State<FileViewScreen> createState() => _FileViewScreenState();
}

class _FileViewScreenState extends State<FileViewScreen> {
  final _cancel = Cancel();
  File? _copy;
  double? _progress;
  String? _error, _text;
  bool _ready = false;
  bool _wrap = true;

  @override
  void initState() {
    super.initState();
    _load();
  }

  Future<void> _load() async {
    try {
      final copy = _copy = await PhoneFiles.partOf('view-${DateTime.now().microsecondsSinceEpoch}');
      final ok = await widget.load(copy, (done, total) {
        if (mounted && total > 0) setState(() => _progress = done / total);
      }, _cancel);
      if (!ok || !mounted) return;
      final text = _isPicture(widget.file) ? null : utf8.decode(await copy.readAsBytes(), allowMalformed: true);
      if (!mounted) return;
      setState(() {
        _text = text;
        _ready = true;
      });
    } catch (e) {
      if (mounted) setState(() => _error = '$e');
    } finally {
      if (!mounted) _copy?.delete().ignore();
    }
  }

  @override
  void dispose() {
    _cancel();
    _copy?.delete().ignore();
    super.dispose();
  }

  void _download() {
    widget.onDownload();
    Navigator.of(context).pop();
  }

  @override
  Widget build(BuildContext context) {
    final text = _text;
    return Scaffold(
      backgroundColor: text == null ? Colors.black : null,
      appBar: AppBar(
        title: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
          Text(widget.file.name, overflow: TextOverflow.ellipsis, style: Theme.of(context).textTheme.titleMedium),
          Text(formatBytes(widget.file.size), style: Theme.of(context).textTheme.bodySmall),
        ]),
        actions: [
          if (text != null)
            IconButton(
              tooltip: _wrap ? "Don't break long lines" : 'Break long lines',
              onPressed: () => setState(() => _wrap = !_wrap),
              icon: Icon(_wrap ? Icons.wrap_text : Icons.notes),
            ),
          IconButton(tooltip: 'Download', onPressed: _download, icon: const Icon(Icons.download)),
        ],
      ),
      body: _error != null
          ? Center(child: Padding(padding: const EdgeInsets.all(32), child: Text(_error!, textAlign: TextAlign.center)))
          : !_ready
              ? Center(child: CircularProgressIndicator(value: _progress))
              : text == null
                  ? InteractiveViewer(
                      maxScale: 12,
                      child: Center(
                        child: Image.file(
                          _copy!,
                          errorBuilder: (_, _, _) => const Text('This picture can\'t be shown here. Download it instead.'),
                        ),
                      ),
                    )
                  : _TextView(text: text, wrap: _wrap),
    );
  }
}

/// Line by line, so that long files stay fast.
class _TextView extends StatelessWidget {
  const _TextView({required this.text, required this.wrap});
  final String text;
  final bool wrap;

  static const _style = TextStyle(fontFamily: 'monospace', fontSize: 12.5, height: 1.35);

  @override
  Widget build(BuildContext context) {
    final lines = const LineSplitter().convert(text);
    if (lines.isEmpty) return const Center(child: Text('This file is empty.'));
    final list = ListView.builder(
      padding: const EdgeInsets.all(12),
      itemCount: lines.length,
      itemBuilder: (_, i) => Text(lines[i], style: _style, softWrap: wrap, maxLines: wrap ? null : 1),
    );
    if (wrap) return SelectionArea(child: list);
    final longest = lines.fold(0, (n, l) => l.length > n ? l.length : n);
    return SelectionArea(
      child: SingleChildScrollView(
        scrollDirection: Axis.horizontal,
        child: SizedBox(
          width: (longest * 7.8 + 24).clamp(MediaQuery.sizeOf(context).width, 20000),
          child: list,
        ),
      ),
    );
  }
}
