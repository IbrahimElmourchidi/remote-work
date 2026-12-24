import 'dart:async';
import 'dart:math' as math;

import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';
import 'package:xterm2/xterm.dart';

import '../models/computer.dart';
import '../models/device.dart';
import '../services/agent_connection.dart';
import '../services/phone_files.dart';
import '../services/prefs.dart';
import '../services/terminals.dart';
import '../services/transfers.dart';
import '../widgets/key_bar.dart';

/// The terminals of a computer. What runs in them goes on when the phone
/// leaves; `rw term` shows the same ones on the computer.
class TerminalScreen extends StatefulWidget {
  const TerminalScreen({super.key, required this.device, required this.connect, required this.transfers});

  final SavedDevice device;

  /// Opens a connection for tools.
  final Future<AgentConnection> Function() connect;
  final Transfers transfers;

  @override
  State<TerminalScreen> createState() => _TerminalScreenState();
}

class _TerminalScreenState extends State<TerminalScreen> {
  late final _terminals = Terminals(widget.connect, windows: widget.device.os == 'windows')
    ..takeModifiers = _modifiers.take
    ..onBell = HapticFeedback.mediumImpact
    ..onEmpty = _leave
    ..onError = _notice;
  final _modifiers = StickyModifiers();

  /// Tells the size before there is a terminal to show.
  late final _placeholder = Terminal(onResize: (cols, rows, _, _) => _terminals.size = (cols, rows));
  final _focus = FocusNode();
  final _view = GlobalKey<TerminalViewState>();
  double _fontSize = Prefs.terminalFontSize;

  /// Not sent yet.
  final _draft = TextEditingController();

  late final AppLifecycleListener _lifecycle;
  Timer? _sleep;

  @override
  void initState() {
    super.initState();
    _lifecycle = AppLifecycleListener(
      // A look at another app is over soon; the connection may stay that long.
      onHide: () => _sleep = Timer(const Duration(seconds: 20), _terminals.sleep),
      onShow: () {
        _sleep?.cancel();
        _terminals.wakeUp();
      },
    );
    _terminals.addListener(_onChange);
  }

  @override
  void dispose() {
    _lifecycle.dispose();
    _sleep?.cancel();
    _terminals.dispose();
    _modifiers.dispose();
    _focus.dispose();
    _draft.dispose();
    super.dispose();
  }

  TerminalTab? _shown;

  void _onChange() {
    if (_shown != _terminals.current) {
      _shown?.controller.removeListener(_onSelection);
      _shown = _terminals.current;
      _shown?.controller.addListener(_onSelection);
    }
    setState(() {});
  }

  void _onSelection() => setState(() {});

  void _leave([GoTo? next]) {
    if (mounted && (ModalRoute.of(context)?.isActive ?? false)) {
      Navigator.of(context).popUntil((r) => r == ModalRoute.of(context));
      Navigator.of(context).pop(next);
    }
  }

  void _notice(String text) => ScaffoldMessenger.of(context)
    ..hideCurrentSnackBar()
    ..showSnackBar(SnackBar(content: Text(text)));

  // ------------------------------------------------------------- text size

  final _fingers = <int, Offset>{};
  double? _pinchStart;
  double _sizeAtStart = 13;

  void _fingerMoved(PointerEvent e) {
    if (!_fingers.containsKey(e.pointer)) return;
    _fingers[e.pointer] = e.localPosition;
    if (_fingers.length != 2) return;
    final [a, b] = _fingers.values.toList();
    final distance = (a - b).distance;
    if (_pinchStart == null) {
      _pinchStart = distance;
      _sizeAtStart = _fontSize;
    } else {
      _setFontSize(_sizeAtStart * distance / _pinchStart!);
    }
  }

  void _fingerUp(PointerEvent e) {
    _fingers.remove(e.pointer);
    if (_pinchStart != null) Prefs.terminalFontSize = _fontSize;
    _pinchStart = null;
  }

  /// In steps: every size arranges all text again.
  void _setFontSize(double size) {
    final next = ((size * 2).round() / 2).clamp(6.0, 28.0);
    if (next != _fontSize) setState(() => _fontSize = next);
  }

  // ------------------------------------------------------------- actions

  void _press(Object key) {
    final t = _terminals.current?.terminal;
    if (t == null) return;
    if (key is TerminalKey) {
      final held = _modifiers.take();
      t.keyInput(
        key,
        ctrl: held.contains('ctrl'),
        alt: held.contains('alt'),
        shift: held.contains('shift'),
      );
    } else {
      t.textInput(key as String);
    }
  }

  void _toggleKeyboard() {
    if (MediaQuery.viewInsetsOf(context).bottom > 0) {
      _view.currentState?.closeKeyboard();
      _focus.unfocus();
    } else {
      _view.currentState?.requestKeyboard();
    }
  }

  void _copy() {
    final t = _terminals.current;
    final range = t?.controller.selection;
    if (range == null) return;
    Clipboard.setData(ClipboardData(text: t!.terminal.buffer.getText(range, true)));
    t.controller.clearSelection();
    _notice('Copied');
  }

  Future<void> _paste() async {
    final text = (await Clipboard.getData(Clipboard.kTextPlain))?.text;
    if (text == null || text.isEmpty) return _notice('Nothing was copied on this phone.');
    _terminals.current?.terminal.paste(text);
  }

  /// Like typing it, and then Enter.
  void _run(String text) {
    final t = _terminals.current?.terminal;
    if (t == null || !_terminals.connected) return _notice('Not connected.');
    t.paste(text);
    // On its own, or some programs take it for a part of the text.
    Timer(const Duration(milliseconds: 80), () => t.keyInput(TerminalKey.enter));
  }

  Future<void> _write() async {
    final send = await showModalBottomSheet<bool>(
      context: context,
      isScrollControlled: true,
      showDragHandle: true,
      builder: (ctx) => _WriteSheet(text: _draft),
    );
    if (send == null || !mounted || _draft.text.isEmpty) return;
    if (!_terminals.connected) return _notice('Not connected. Your text is kept.');
    send ? _run(_draft.text) : _terminals.current?.terminal.paste(_draft.text);
    _draft.clear();
  }

  Future<void> _sendFiles() async {
    final target = _terminals.current;
    final List<PhoneFile> picked;
    try {
      picked = await PhoneFiles.pick();
    } on PlatformException catch (e) {
      return _notice('${e.message}');
    }
    if (picked.isEmpty || !mounted) return;
    _notice(picked.length == 1 ? 'Sending ${picked.single.name}…' : 'Sending ${picked.length} files…');
    for (final f in picked) {
      final t = widget.transfers.upload(widget.device, f);
      if (!await t.finished) {
        if (mounted && t.error != null) _notice('${t.name}: ${t.error}');
        continue;
      }
      if (!mounted) return;
      target?.terminal.paste('${quotePath(t.result!.path, windows: _terminals.windows)} ');
      _notice('${t.name} is on the computer; its path is typed.');
      widget.transfers.remove(t);
    }
  }

  Future<void> _commands() async {
    final command = await showModalBottomSheet<String>(
      context: context,
      isScrollControlled: true,
      showDragHandle: true,
      builder: (_) => const _CommandsSheet(),
    );
    if (command != null) _run(command);
  }

  Future<void> _closeCurrent() async {
    final t = _terminals.current;
    if (t == null) return;
    final sure = await showDialog<bool>(
      context: context,
      builder: (ctx) => AlertDialog(
        title: const Text('End this terminal?'),
        content: Text('"${t.title.value}" and the program that runs in it stop on the computer. '
            'If you only leave this screen, it keeps running.'),
        actions: [
          TextButton(onPressed: () => Navigator.pop(ctx, false), child: const Text('Cancel')),
          FilledButton(onPressed: () => Navigator.pop(ctx, true), child: const Text('End it')),
        ],
      ),
    );
    if (sure ?? false) _terminals.close(t);
  }

  // ------------------------------------------------------------- build

  static final _keys = [
    barKey('Esc', TerminalKey.escape),
    barKey('Tab', TerminalKey.tab),
    barKey('↑', TerminalKey.arrowUp, repeats: true),
    barKey('↓', TerminalKey.arrowDown, repeats: true),
    barKey('⏎', TerminalKey.enter),
    barKey('^C', '\x03'),
    barKey('←', TerminalKey.arrowLeft, repeats: true),
    barKey('→', TerminalKey.arrowRight, repeats: true),
    barKey('⇧Tab', '\x1b[Z'),
    for (final c in ['/', '-', '|', '~', '*', '&', r'$']) barKey(c, c),
    barKey('^D', '\x04'),
    barKey('^R', '\x12'),
    barKey('^Z', '\x1a'),
    barKey('^L', '\x0c'),
    barKey('Home', TerminalKey.home),
    barKey('End', TerminalKey.end),
    barKey('PgUp', TerminalKey.pageUp, repeats: true),
    barKey('PgDn', TerminalKey.pageDown, repeats: true),
    barKey('Del', TerminalKey.delete, repeats: true),
  ];

  @override
  Widget build(BuildContext context) {
    const theme = TerminalThemes.defaultTheme;
    final scheme = Theme.of(context).colorScheme;
    final tab = _terminals.current;
    final selecting = tab?.controller.selection != null;
    return Scaffold(
      backgroundColor: theme.background,
      appBar: AppBar(
        toolbarHeight: 48,
        titleSpacing: 0,
        backgroundColor: scheme.surfaceContainer,
        title: _Tabs(terminals: _terminals, computer: widget.device.name),
        actions: selecting
            ? [
                TextButton.icon(onPressed: _copy, icon: const Icon(Icons.content_copy, size: 18), label: const Text('Copy')),
                IconButton(
                  tooltip: 'Clear the selection',
                  onPressed: tab!.controller.clearSelection,
                  icon: const Icon(Icons.close),
                ),
              ]
            : [
                IconButton(tooltip: 'New terminal', onPressed: _terminals.connected ? _terminals.open : null, icon: const Icon(Icons.add)),
                _menu(),
              ],
      ),
      body: SafeArea(
        top: false,
        child: Column(children: [
          if (!_terminals.connected)
            _Banner(
              text: _terminals.problem ?? 'Connecting to ${widget.device.name}…',
              busy: !_terminals.givenUp,
            ),
          Expanded(
            child: Listener(
              onPointerDown: (e) => _fingers[e.pointer] = e.localPosition,
              onPointerMove: _fingerMoved,
              onPointerUp: _fingerUp,
              onPointerCancel: _fingerUp,
              child: TerminalView(
                tab?.terminal ?? _placeholder,
                key: _view,
                controller: tab?.controller,
                focusNode: _focus,
                theme: theme,
                textStyle: TerminalStyle(fontSize: _fontSize),
                padding: const EdgeInsets.fromLTRB(6, 4, 6, 0),
                deleteDetection: true,
                keyboardType: TextInputType.visiblePassword, // no autocorrect
                readOnly: tab == null,
                onHyperlinkTap: (uri) {
                  Clipboard.setData(ClipboardData(text: uri));
                  _notice('Link copied');
                },
              ),
            ),
          ),
          KeyBar(
            modifiers: _modifiers,
            modifierKeys: const [('Ctrl', 'ctrl'), ('Alt', 'alt')],
            keys: _keys,
            onKey: _press,
            leading: [
              IconButton(tooltip: 'Keyboard', onPressed: _toggleKeyboard, icon: const Icon(Icons.keyboard_outlined)),
            ],
            trailing: [
              IconButton(tooltip: 'Write or dictate', onPressed: _write, icon: const Icon(Icons.edit_note)),
            ],
          ),
        ]),
      ),
    );
  }

  Widget _menu() => PopupMenuButton<VoidCallback>(
        tooltip: 'More',
        onSelected: (action) => action(),
        itemBuilder: (_) => [
          _item(Icons.content_paste, 'Paste', _paste),
          _item(Icons.bolt, 'My commands', _commands),
          if (PhoneFiles.canPick && widget.device.features.contains('files'))
            _item(Icons.attach_file, 'Send a file or picture', _sendFiles),
          _item(Icons.text_increase, 'Larger text', () => _changeFont(1)),
          _item(Icons.text_decrease, 'Smaller text', () => _changeFont(-1)),
          _item(Icons.desktop_windows_outlined, 'Show the screen', () => _leave(GoTo.screen)),
          _item(Icons.stop_circle_outlined, 'End this terminal', _closeCurrent),
        ],
      );

  PopupMenuItem<VoidCallback> _item(IconData icon, String label, VoidCallback action) => PopupMenuItem(
        value: action,
        child: Row(children: [Icon(icon, size: 20), const SizedBox(width: 14), Text(label)]),
      );

  void _changeFont(double by) {
    _setFontSize(_fontSize + by);
    Prefs.terminalFontSize = _fontSize;
  }
}

/// So that a shell takes it for one word.
String quotePath(String path, {required bool windows}) {
  if (RegExp(r'^[\w./\\:+@%,=-]+$').hasMatch(path)) return path;
  return windows ? '"$path"' : "'${path.replaceAll("'", r"'\''")}'";
}

class _Tabs extends StatelessWidget {
  const _Tabs({required this.terminals, required this.computer});
  final Terminals terminals;
  final String computer;

  @override
  Widget build(BuildContext context) {
    final text = Theme.of(context).textTheme;
    final tabs = terminals.tabs;
    if (tabs.length < 2) {
      final only = terminals.current;
      return Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
        Text(computer, style: text.titleSmall, maxLines: 1, overflow: TextOverflow.ellipsis),
        if (only != null)
          ValueListenableBuilder(
            valueListenable: only.title,
            builder: (_, title, _) => Text(title, style: text.bodySmall, maxLines: 1, overflow: TextOverflow.ellipsis),
          ),
      ]);
    }
    return SizedBox(
      height: 40,
      child: ListView(scrollDirection: Axis.horizontal, children: [
        for (final t in tabs)
          Padding(
            padding: const EdgeInsets.symmetric(horizontal: 3),
            child: ChoiceChip(
              showCheckmark: false,
              visualDensity: VisualDensity.compact,
              selected: t == terminals.current,
              onSelected: (_) => terminals.select(t),
              label: ValueListenableBuilder(
                valueListenable: t.title,
                builder: (_, title, _) => ConstrainedBox(
                  constraints: const BoxConstraints(maxWidth: 130),
                  child: Text(title.isEmpty ? 'Terminal ${t.id}' : title, overflow: TextOverflow.ellipsis),
                ),
              ),
            ),
          ),
      ]),
    );
  }
}

class _Banner extends StatelessWidget {
  const _Banner({required this.text, required this.busy});
  final String text;
  final bool busy;

  @override
  Widget build(BuildContext context) {
    final scheme = Theme.of(context).colorScheme;
    return ColoredBox(
      color: scheme.secondaryContainer,
      child: Padding(
        padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 8),
        child: Row(children: [
          if (busy)
            const SizedBox.square(dimension: 16, child: CircularProgressIndicator(strokeWidth: 2))
          else
            Icon(Icons.link_off, size: 18, color: scheme.onSecondaryContainer),
          const SizedBox(width: 12),
          Expanded(child: Text(text, style: TextStyle(color: scheme.onSecondaryContainer, fontSize: 13))),
        ]),
      ),
    );
  }
}

/// A normal text field: with dictation, corrections, and languages a terminal
/// has trouble with.
class _WriteSheet extends StatelessWidget {
  const _WriteSheet({required this.text});
  final TextEditingController text;

  @override
  Widget build(BuildContext context) => Padding(
        padding: EdgeInsets.fromLTRB(16, 0, 16, 16 + math.max(MediaQuery.viewInsetsOf(context).bottom, MediaQuery.paddingOf(context).bottom)),
        child: Column(mainAxisSize: MainAxisSize.min, children: [
          TextField(
            controller: text,
            autofocus: true,
            minLines: 3,
            maxLines: 8,
            textCapitalization: TextCapitalization.none,
            decoration: const InputDecoration(
              border: OutlineInputBorder(),
              hintText: 'Write or dictate, then send it to the terminal',
            ),
          ),
          const SizedBox(height: 12),
          Row(mainAxisAlignment: MainAxisAlignment.end, children: [
            TextButton(onPressed: () => Navigator.pop(context, false), child: const Text('Only insert')),
            const SizedBox(width: 8),
            FilledButton.icon(
              onPressed: () => Navigator.pop(context, true),
              icon: const Icon(Icons.keyboard_return, size: 18),
              label: const Text('Send'),
            ),
          ]),
        ]),
      );
}

/// Commands that are used often.
class _CommandsSheet extends StatefulWidget {
  const _CommandsSheet();

  @override
  State<_CommandsSheet> createState() => _CommandsSheetState();
}

class _CommandsSheetState extends State<_CommandsSheet> {
  final _new = TextEditingController();

  @override
  void dispose() {
    _new.dispose();
    super.dispose();
  }

  void _set(List<String> all) => setState(() => Prefs.commands = all);

  void _add() {
    final text = _new.text.trim();
    if (text.isEmpty) return;
    _new.clear();
    _set([...Prefs.commands.where((c) => c != text), text]);
  }

  @override
  Widget build(BuildContext context) {
    final all = Prefs.commands;
    return Padding(
      padding: EdgeInsets.fromLTRB(8, 0, 8, 12 + math.max(MediaQuery.viewInsetsOf(context).bottom, MediaQuery.paddingOf(context).bottom)),
      child: Column(mainAxisSize: MainAxisSize.min, children: [
        if (all.isEmpty)
          const Padding(
            padding: EdgeInsets.fromLTRB(16, 4, 16, 12),
            child: Text('Save what you run often, like "claude" or "git pull", and start it with one tap.'),
          ),
        Flexible(
          child: ListView(shrinkWrap: true, children: [
            for (final c in all)
              ListTile(
                dense: true,
                leading: const Icon(Icons.bolt),
                title: Text(c, style: const TextStyle(fontFamily: 'monospace')),
                onTap: () => Navigator.pop(context, c),
                trailing: IconButton(
                  tooltip: 'Delete',
                  onPressed: () => _set([...all.where((o) => o != c)]),
                  icon: const Icon(Icons.delete_outline, size: 20),
                ),
              ),
          ]),
        ),
        Padding(
          padding: const EdgeInsets.symmetric(horizontal: 12),
          child: TextField(
            controller: _new,
            autocorrect: false,
            style: const TextStyle(fontFamily: 'monospace'),
            decoration: InputDecoration(
              hintText: 'New command',
              suffixIcon: IconButton(tooltip: 'Save', onPressed: _add, icon: const Icon(Icons.add)),
            ),
            onSubmitted: (_) => _add(),
          ),
        ),
      ]),
    );
  }
}
