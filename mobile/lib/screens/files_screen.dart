import 'dart:async';

import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import '../models/computer.dart';
import '../models/device.dart';
import '../models/traffic.dart';
import '../services/computer_client.dart';
import '../services/computers.dart';
import '../services/phone_files.dart';
import '../services/prefs.dart';
import '../services/transfers.dart';
import '../widgets/transfer_tile.dart';
import 'file_view_screen.dart';

/// `3 Mar 14:05`, with the year once it is another one.
String shortDate(DateTime t, {DateTime? now}) {
  const months = ['Jan', 'Feb', 'Mar', 'Apr', 'May', 'Jun', 'Jul', 'Aug', 'Sep', 'Oct', 'Nov', 'Dec'];
  final n = now ?? DateTime.now();
  final time = '${t.hour.toString().padLeft(2, '0')}:${t.minute.toString().padLeft(2, '0')}';
  if (t.year == n.year && t.month == n.month && t.day == n.day) return time;
  return t.year == n.year ? '${t.day} ${months[t.month - 1]} $time' : '${t.day} ${months[t.month - 1]} ${t.year}';
}

IconData fileIcon(RemoteFile f) {
  if (f.dir) return Icons.folder;
  return switch (extensionOf(f.name)) {
    'png' || 'jpg' || 'jpeg' || 'gif' || 'webp' || 'bmp' || 'svg' || 'heic' => Icons.image_outlined,
    'mp4' || 'mkv' || 'mov' || 'avi' || 'webm' => Icons.movie_outlined,
    'mp3' || 'wav' || 'ogg' || 'm4a' || 'flac' || 'opus' => Icons.audiotrack_outlined,
    'zip' || 'gz' || 'xz' || 'zst' || 'rar' || '7z' || 'tar' || 'tgz' => Icons.folder_zip_outlined,
    'pdf' => Icons.picture_as_pdf_outlined,
    'apk' => Icons.android,
    _ => canShowAsText(f) ? Icons.description_outlined : Icons.insert_drive_file_outlined,
  };
}

/// Folders and files of a computer: look at them, get them, send others there.
class FilesScreen extends StatefulWidget {
  const FilesScreen({super.key, required this.device, required this.computers, required this.transfers});

  final SavedDevice device;
  final Computers computers;
  final Transfers transfers;

  @override
  State<FilesScreen> createState() => _FilesScreenState();
}

class _FilesScreenState extends State<FilesScreen> {
  RemoteFolder? _folder;
  String? _error;
  bool _loading = true;

  /// Only the answer to the last question counts.
  int _asked = 0;

  bool _searching = false;
  final _search = TextEditingController();
  final _scroll = ScrollController();

  @override
  void initState() {
    super.initState();
    _open(Prefs.folder(widget.device.id), first: true);
  }

  @override
  void dispose() {
    _search.dispose();
    _scroll.dispose();
    super.dispose();
  }

  Future<void> _open(String? path, {bool first = false, bool again = false}) async {
    final asked = ++_asked;
    setState(() => _loading = true);
    try {
      final folder = await widget.computers.withFiles(widget.device, (f) => f.list(path));
      if (!mounted || asked != _asked) return;
      setState(() {
        _folder = folder;
        _error = null;
        _loading = false;
        if (!again) {
          _searching = false;
          _search.clear();
        }
      });
      if (!again && _scroll.hasClients) _scroll.jumpTo(0);
      Prefs.setFolder(widget.device.id, folder.path);
    } on FileException catch (e) {
      if (!mounted || asked != _asked) return;
      // The folder from last time may be gone.
      if (first && path != null && !e.lost) return _open(null);
      setState(() {
        _loading = false;
        _error = e.message;
      });
      if (_folder != null) _notice(e.message);
    }
  }

  void _notice(String text) => ScaffoldMessenger.of(context)
    ..hideCurrentSnackBar()
    ..showSnackBar(SnackBar(content: Text(text)));

  void _tap(RemoteFile f) {
    if (f.dir) {
      _open(f.path);
    } else if (canShow(f)) {
      Navigator.of(context).push(MaterialPageRoute<void>(
        builder: (_) => FileViewScreen(
          file: f,
          load: (target, onProgress, cancel) => widget.computers
              .withFiles(widget.device, (c) => c.download(f.path, target, onProgress: onProgress, cancel: cancel)),
          onDownload: () => _download(f),
        ),
      ));
    } else {
      _download(f);
    }
  }

  void _download(RemoteFile f) => widget.transfers.download(widget.device, f);

  Future<void> _upload() async {
    final List<PhoneFile> picked;
    try {
      picked = await PhoneFiles.pick();
    } on PlatformException catch (e) {
      return _notice('${e.message}');
    }
    final dir = _folder?.path;
    final all = [for (final f in picked) widget.transfers.upload(widget.device, f, dir: dir).finished];
    if (all.isEmpty) return;
    await Future.wait(all);
    if (mounted && _folder?.path == dir) _open(dir, again: true);
  }

  Future<void> _menu(RemoteFile f) async {
    final action = await showModalBottomSheet<VoidCallback>(
      context: context,
      showDragHandle: true,
      builder: (ctx) {
        ListTile item(IconData icon, String label, VoidCallback action) =>
            ListTile(leading: Icon(icon), title: Text(label), onTap: () => Navigator.pop(ctx, action));
        return SafeArea(
          child: Column(mainAxisSize: MainAxisSize.min, children: [
            ListTile(
              title: Text(f.name),
              subtitle: Text([
                if (!f.dir) formatBytes(f.size),
                if (f.modified > 0) shortDate(DateTime.fromMillisecondsSinceEpoch(f.modified * 1000)),
              ].join(' · ')),
            ),
            if (f.dir || canShow(f)) item(f.dir ? Icons.folder_open : Icons.visibility_outlined, 'Open', () => _tap(f)),
            if (!f.dir) item(Icons.download, 'Download', () => _download(f)),
            item(Icons.content_copy, 'Copy its path', () {
              Clipboard.setData(ClipboardData(text: f.path));
              _notice('Path copied');
            }),
          ]),
        );
      },
    );
    action?.call();
  }

  List<RemoteFile> get _visible {
    final wanted = _search.text.trim().toLowerCase();
    final all = [
      for (final f in _folder?.entries ?? const <RemoteFile>[])
        if ((Prefs.hiddenFiles || !f.name.startsWith('.')) && f.name.toLowerCase().contains(wanted)) f,
    ];
    if (Prefs.newestFirst) all.sort((a, b) => b.modified.compareTo(a.modified));
    return all;
  }

  @override
  Widget build(BuildContext context) {
    final folder = _folder;
    final parent = folder?.parent;
    final visible = _visible;
    return PopScope(
      // Back = up, until the top.
      canPop: !_searching && parent == null,
      onPopInvokedWithResult: (popped, _) {
        if (popped) return;
        if (_searching) {
          setState(() {
            _searching = false;
            _search.clear();
          });
        } else {
          _open(parent);
        }
      },
      child: Scaffold(
        appBar: AppBar(
          leading: IconButton(
            tooltip: 'Close',
            onPressed: () => Navigator.of(context).pop(),
            icon: const Icon(Icons.close),
          ),
          title: _searching
              ? TextField(
                  controller: _search,
                  autofocus: true,
                  onChanged: (_) => setState(() {}),
                  decoration: const InputDecoration(hintText: 'Search in this folder', border: InputBorder.none),
                )
              : Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
                  Text(folder == null ? 'Files' : nameOfPath(folder.path), overflow: TextOverflow.ellipsis),
                  Text(widget.device.name, style: Theme.of(context).textTheme.bodySmall),
                ]),
          actions: [
            IconButton(
              tooltip: _searching ? 'Stop searching' : 'Search',
              onPressed: () => setState(() {
                _searching = !_searching;
                _search.clear();
              }),
              icon: Icon(_searching ? Icons.search_off : Icons.search),
            ),
            PopupMenuButton<VoidCallback>(
              tooltip: 'Sort and hidden files',
              onSelected: (a) => setState(a),
              itemBuilder: (_) => [
                CheckedPopupMenuItem(
                  checked: Prefs.newestFirst,
                  value: () => Prefs.newestFirst = !Prefs.newestFirst,
                  child: const Text('Newest first'),
                ),
                CheckedPopupMenuItem(
                  checked: Prefs.hiddenFiles,
                  value: () => Prefs.hiddenFiles = !Prefs.hiddenFiles,
                  child: const Text('Hidden files'),
                ),
              ],
            ),
          ],
          bottom: folder == null
              ? null
              : PreferredSize(
                  preferredSize: const Size.fromHeight(84),
                  child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
                    _Places(folder: folder, onOpen: _open),
                    _Path(path: folder.path, onOpen: _open),
                  ]),
                ),
        ),
        floatingActionButton: folder != null && PhoneFiles.canPick
            ? FloatingActionButton.extended(
                onPressed: _upload,
                icon: const Icon(Icons.upload),
                label: const Text('Send files here'),
              )
            : null,
        // Here the button above keeps clear of it.
        bottomNavigationBar: Material(
          color: Theme.of(context).colorScheme.surfaceContainerHigh,
          child: TransferList(transfers: widget.transfers, deviceId: widget.device.id, most: 3, atBottom: true),
        ),
        body: Column(children: [
          SizedBox(height: 3, child: _loading ? const LinearProgressIndicator() : null),
          Expanded(
            child: folder == null
                ? (_loading ? const SizedBox.shrink() : _Failed(message: _error ?? '', onRetry: () => _open(null)))
                : RefreshIndicator(
                    onRefresh: () => _open(folder.path, again: true),
                    child: ListView.builder(
                      controller: _scroll,
                      physics: const AlwaysScrollableScrollPhysics(),
                      padding: const EdgeInsets.only(bottom: 88),
                      itemCount: visible.isEmpty ? 1 : visible.length,
                      itemBuilder: (_, i) {
                        if (visible.isEmpty) {
                          return Padding(
                            padding: const EdgeInsets.all(40),
                            child: Text(
                              _search.text.isEmpty ? 'This folder is empty.' : 'Nothing here has that name.',
                              textAlign: TextAlign.center,
                            ),
                          );
                        }
                        final f = visible[i];
                        return _FileTile(file: f, onTap: () => _tap(f), onMenu: () => _menu(f));
                      },
                    ),
                  ),
          ),
        ]),
      ),
    );
  }
}

String nameOfPath(String path) {
  final parts = path.split(RegExp(r'[/\\]')).where((p) => p.isNotEmpty);
  return parts.isEmpty ? path : parts.last;
}

/// Every folder on the way to [path]: name and path.
List<(String, String)> foldersTo(String path) {
  if (!path.contains(r'\')) {
    var at = '';
    return [
      ('/', '/'),
      for (final p in path.split('/').where((p) => p.isNotEmpty)) (p, at += '/$p'),
    ];
  }
  var at = path.startsWith(r'\\') ? r'\' : '';
  return [
    for (final (i, p) in path.split(r'\').where((p) => p.isNotEmpty).indexed)
      // `C:` alone means something else.
      (p, i == 0 && p.endsWith(':') ? '${at = p}\\' : at += at.isEmpty ? p : '\\$p'),
  ];
}

class _Places extends StatelessWidget {
  const _Places({required this.folder, required this.onOpen});
  final RemoteFolder folder;
  final void Function(String path) onOpen;

  @override
  Widget build(BuildContext context) => SizedBox(
        height: 44,
        child: ListView(
          scrollDirection: Axis.horizontal,
          padding: const EdgeInsets.symmetric(horizontal: 12),
          children: [
            for (final (name, path) in folder.places)
              Padding(
                padding: const EdgeInsets.symmetric(horizontal: 4),
                child: ChoiceChip(
                  label: Text(name),
                  showCheckmark: false,
                  visualDensity: VisualDensity.compact,
                  selected: path == folder.path,
                  onSelected: (_) => onOpen(path),
                ),
              ),
          ],
        ),
      );
}

class _Path extends StatelessWidget {
  const _Path({required this.path, required this.onOpen});
  final String path;
  final void Function(String path) onOpen;

  @override
  Widget build(BuildContext context) {
    final style = Theme.of(context).textTheme.bodySmall;
    return SizedBox(
      height: 40,
      child: SingleChildScrollView(
        scrollDirection: Axis.horizontal,
        reverse: true, // the end is what matters
        padding: const EdgeInsets.symmetric(horizontal: 12),
        child: Row(children: [
          for (final (i, (name, to)) in foldersTo(path).indexed) ...[
            if (i > 1 || (i == 1 && name != '/' && path.contains(r'\'))) Icon(Icons.chevron_right, size: 14, color: style?.color),
            InkWell(
              onTap: () => onOpen(to),
              borderRadius: BorderRadius.circular(6),
              child: Padding(padding: const EdgeInsets.symmetric(horizontal: 5, vertical: 8), child: Text(name, style: style)),
            ),
          ],
        ]),
      ),
    );
  }
}

class _FileTile extends StatelessWidget {
  const _FileTile({required this.file, required this.onTap, required this.onMenu});
  final RemoteFile file;
  final VoidCallback onTap, onMenu;

  @override
  Widget build(BuildContext context) {
    final scheme = Theme.of(context).colorScheme;
    return ListTile(
      dense: true,
      leading: Icon(fileIcon(file), color: file.dir ? scheme.primary : scheme.onSurfaceVariant),
      title: Text(file.name, maxLines: 2, overflow: TextOverflow.ellipsis),
      subtitle: Text([
        if (!file.dir) formatBytes(file.size),
        if (file.modified > 0) shortDate(DateTime.fromMillisecondsSinceEpoch(file.modified * 1000)),
      ].join(' · ')),
      trailing: IconButton(tooltip: 'More', onPressed: onMenu, icon: const Icon(Icons.more_vert, size: 20)),
      onTap: onTap,
      onLongPress: onMenu,
    );
  }
}

class _Failed extends StatelessWidget {
  const _Failed({required this.message, required this.onRetry});
  final String message;
  final VoidCallback onRetry;

  @override
  Widget build(BuildContext context) => Center(
        child: Padding(
          padding: const EdgeInsets.all(32),
          child: Column(mainAxisSize: MainAxisSize.min, children: [
            const Icon(Icons.cloud_off, size: 48),
            const SizedBox(height: 16),
            Text(message, textAlign: TextAlign.center),
            const SizedBox(height: 16),
            FilledButton(onPressed: onRetry, child: const Text('Try again')),
          ]),
        ),
      );
}
