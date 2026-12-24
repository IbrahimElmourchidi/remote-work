import 'dart:async';
import 'dart:math' as math;

import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import '../models/computer.dart';
import '../models/device.dart';
import '../services/agent_connection.dart';
import '../services/computers.dart';
import '../services/device_store.dart';
import '../services/discovery.dart';
import '../services/message_hub.dart';
import '../services/notifier.dart';
import '../services/phone_files.dart';
import '../services/transfers.dart';
import '../widgets/computer_sheet.dart';
import '../widgets/messages.dart';
import '../widgets/transfer_tile.dart';
import 'files_screen.dart';
import 'remote_screen.dart';
import 'scan_screen.dart';
import 'terminal_screen.dart';

class HomeScreen extends StatefulWidget {
  const HomeScreen({super.key, required this.computers, required this.hub, required this.transfers});
  final Computers computers;
  final MessageHub hub;
  final Transfers transfers;

  @override
  State<HomeScreen> createState() => _HomeScreenState();
}

class _HomeScreenState extends State<HomeScreen> {
  Computers get computers => widget.computers;
  DeviceStore get store => computers.store;
  LanDiscovery get discovery => computers.discovery;
  MessageHub get hub => widget.hub;
  Transfers get transfers => widget.transfers;

  /// Something of a computer is open, or about to.
  bool _inside = false;

  @override
  void initState() {
    super.initState();
    discovery.start();
    Notifier.onTap = _onNotification;
    PhoneFiles.shared.addListener(_onShared);
    _lifecycle = AppLifecycleListener(onStateChange: _onLifecycle);
    _onLifecycle(WidgetsBinding.instance.lifecycleState);
  }

  @override
  void dispose() {
    _lifecycle.dispose();
    PhoneFiles.shared.removeListener(_onShared);
    super.dispose();
  }

  late final AppLifecycleListener _lifecycle;

  /// On Android this code outlives the window: it also runs in the background,
  /// before a window is opened and after it was swiped away.
  bool _newWindow = true;

  Future<void> _onLifecycle(AppLifecycleState? state) async {
    if (state == AppLifecycleState.detached) _newWindow = true;
    if (state != AppLifecycleState.resumed) return;
    hub.retryNow();
    if (!_newWindow) return;
    _newWindow = false;
    final tapped = await Notifier.launchedBy();
    await Notifier.requestPermission();
    if (tapped != null) _onNotification(tapped);
    _onShared();
  }

  /// A message that only tells something opens its computer; the others are
  /// shown first.
  void _onNotification(Tapped t) {
    final d = store.byId(t.deviceId);
    if (d == null || !mounted) return;
    final m = t.message == null ? null : hub.byId(d.id, t.message!);
    if (m?.file != null && t.action == 'download') {
      _download(m!);
    } else if (m != null && (m.ask != null || m.image != null || m.file != null || _inside)) {
      _showMessage(m);
    } else {
      _open(d, GoTo.screen);
    }
  }

  // ------------------------------------------------------------- messages, files

  void _download(HubMessage m) {
    final d = store.byId(m.deviceId);
    if (d == null || m.file == null) return;
    transfers.download(d, m.file!);
    _toast('Downloading ${m.file!.name}…');
  }

  Future<void> _showMessage(HubMessage m) async {
    final d = store.byId(m.deviceId);
    final next = await MessageSheet.show(
      context,
      hub: hub,
      message: m,
      onDownload: () => _download(m),
      canTerminal: d?.features.contains('terminal') ?? false,
    );
    if (next != null && d != null) _open(d, next);
  }

  bool _asking = false;

  /// "Send to computer" was chosen in another app.
  Future<void> _onShared() async {
    final shared = PhoneFiles.shared.value;
    // Before there is a window nobody can choose.
    if (shared == null || _asking || _newWindow || !mounted) return;
    _asking = true;
    PhoneFiles.shared.value = null;
    try {
      final able = store.devices.where((d) => d.features.contains('files')).toList();
      if (able.isEmpty) {
        return _toast(store.devices.isEmpty
            ? 'Add a computer first.'
            : 'None of your computers can receive files yet. Update Remote Work there and connect once.');
      }
      final what = shared.files.isEmpty
          ? 'the text'
          : shared.files.length == 1
              ? shared.files.single.name
              : '${shared.files.length} files';
      final d = await showModalBottomSheet<SavedDevice>(
        context: context,
        showDragHandle: true,
        isScrollControlled: true,
        builder: (ctx) => SafeArea(
          child: Column(mainAxisSize: MainAxisSize.min, children: [
            ListTile(
              title: Text('Send $what to', maxLines: 2, overflow: TextOverflow.ellipsis),
              subtitle: Text(shared.files.isEmpty
                  ? 'It is put on the clipboard: paste it there.'
                  : 'It arrives in Downloads.'),
            ),
            for (final d in able)
              ListTile(
                leading: Icon(_osIcon(d.os)),
                title: Text(d.name),
                onTap: () => Navigator.pop(ctx, d),
              ),
          ]),
        ),
      );
      if (d == null) {
        for (final f in shared.files) {
          PhoneFiles.discard(f);
        }
        return;
      }
      if (shared.text case final text? when shared.files.isEmpty) {
        await _sendText(d, text);
      } else {
        for (final f in shared.files) {
          transfers.upload(d, f);
        }
      }
    } finally {
      _asking = false;
      _onShared(); // more may have come
    }
  }

  Future<void> _sendText(SavedDevice d, String text) async {
    final conn = await _withProgress('Sending to ${d.name}…', () => computers.connect(d, tools: true));
    if (conn == null) return;
    final said = Future.any([
      conn.clipboard.first.then((_) => 'Copied. Paste it on ${d.name}.'),
      conn.errors.first,
    ]);
    conn.setClipboard(text);
    final result = await said.timeout(const Duration(seconds: 6), onTimeout: () => '${d.name} did not answer.')
        .catchError((_) => 'The connection was lost.');
    conn.close();
    if (mounted) _toast(result);
  }

  // ------------------------------------------------------------- connecting

  /// Shows a blocking "connecting" dialog while [task] runs.
  Future<T?> _withProgress<T>(String label, Future<T> Function() task) async {
    final nav = Navigator.of(context);
    showDialog<void>(
      context: context,
      barrierDismissible: false,
      builder: (_) => PopScope(
        canPop: false,
        child: AlertDialog(
          content: Row(children: [
            const SizedBox(width: 28, height: 28, child: CircularProgressIndicator(strokeWidth: 3)),
            const SizedBox(width: 20),
            Expanded(child: Text(label)),
          ]),
        ),
      ),
    );
    try {
      return await task();
    } catch (e) {
      if (mounted) _toast(e is AgentAuthException ? e.toString() : 'Could not connect: $e');
      return null;
    } finally {
      nav.pop();
    }
  }

  void _toast(String msg) =>
      ScaffoldMessenger.of(context).showSnackBar(SnackBar(content: Text(msg)));

  /// Opens something of a computer, and whatever the user goes on to from there.
  Future<void> _open(SavedDevice d, GoTo to, {AgentConnection? conn}) async {
    if (_inside) return;
    _inside = true;
    try {
      GoTo? next = to;
      while (next != null && mounted) {
        next = await switch (next) {
          GoTo.screen => _openScreen(d, conn),
          GoTo.terminal => _push(TerminalScreen(
              device: d,
              connect: () => computers.connect(d, tools: true),
              transfers: transfers,
            )),
          GoTo.files => _push(FilesScreen(device: d, computers: computers, transfers: transfers)),
          GoTo.power => _openSheet(ComputerSheet(device: d, computers: computers)),
        };
        conn = null;
      }
    } finally {
      _inside = false;
    }
  }

  Future<GoTo?> _push(Widget screen) => Navigator.of(context).push(MaterialPageRoute<GoTo>(builder: (_) => screen));

  Future<GoTo?> _openSheet(Widget sheet) => showModalBottomSheet<GoTo>(
        context: context,
        showDragHandle: true,
        isScrollControlled: true,
        useSafeArea: true,
        builder: (_) => sheet,
      );

  Future<GoTo?> _openScreen(SavedDevice d, AgentConnection? conn) async {
    AgentAuthException? authError;
    conn ??= await _withProgress('Connecting to ${d.name}…', () async {
      try {
        return await computers.connect(d);
      } on AgentAuthException catch (e) {
        authError = e;
        rethrow;
      }
    });
    if (!mounted) {
      conn?.close();
      return null;
    }
    if (conn == null) {
      if (authError?.unknownToken ?? false) _pairAgain(d);
      return null;
    }
    final next = await _push(RemoteScreen(conn: conn, name: d.name, reconnect: () => computers.connect(d)));
    SystemChrome.setEnabledSystemUIMode(SystemUiMode.edgeToEdge);
    return next;
  }

  Future<void> _pairAgain(SavedDevice d) async {
    final again = await _confirm('Pair again?',
        '${d.name} does not recognize this phone anymore. Enter the PIN shown on the computer to pair again.');
    if (!again || !mounted) return;
    final e = d.endpoints(discovery.byId(d.id)).first;
    _pairManually(host: e.host, port: e.port);
  }

  Future<void> _pair(PairingCode code) async {
    final internet = code.publicHost != null && code.key != null;
    final conn = await _withProgress('Pairing…', () async {
      try {
        return await AgentConnection.pair(
          lanEndpoint(code.host, code.port),
          pin: code.pin,
          key: code.key,
          tls: code.tls,
          // With no other way in there is no hurry: an iPhone first asks whether
          // the app may use the network.
          lanTimeout: Duration(seconds: internet ? 4 : 12),
        );
      } on AgentUnreachableException {
        // Phone on mobile data or another Wi-Fi: use the internet address from the QR code.
        if (!internet) rethrow;
        return AgentConnection.pair(internetEndpoint(code.publicHost!), pin: '', key: code.key);
      }
    });
    if (conn == null) return;
    final known = store.byId(conn.device.id);
    final device = SavedDevice(
      id: conn.device.id,
      // The user may have given it another name before.
      name: known?.name ?? conn.device.name,
      os: conn.device.os,
      host: code.host,
      port: code.port,
      token: conn.newToken!,
      lastUsed: 0,
      tls: conn.device.tls,
    );
    await computers.remember(device, conn);
    if (!mounted) return;
    _toast('${device.name} saved');
    await _open(device, GoTo.screen, conn: conn);
  }

  // ------------------------------------------------------------- dialogs

  /// Default way to add a computer: scan its QR code, or fall back to the PIN.
  Future<void> _scan({NearbyAgent? nearby}) async {
    final result = await Navigator.of(context).push<Object>(
      MaterialPageRoute(builder: (_) => ScanScreen(computerName: nearby?.name)),
    );
    if (!mounted) return;
    if (result is PairingCode) {
      await _pair(result);
    } else if (result == enterPinInstead) {
      await _pairManually(
        host: nearby?.hosts.first,
        port: nearby?.port,
        title: nearby == null ? null : 'Pair with ${nearby.name}',
      );
    }
  }

  Future<void> _pairManually({String? host, int? port, String? title}) async {
    final result = await showDialog<PairingCode>(
      context: context,
      builder: (_) => _PairDialog(host: host, port: port, title: title),
    );
    if (result != null) await _pair(result);
  }

  Future<bool> _confirm(String title, String body) async {
    final r = await showDialog<bool>(
      context: context,
      builder: (ctx) => AlertDialog(
        title: Text(title),
        content: Text(body),
        actions: [
          TextButton(onPressed: () => Navigator.pop(ctx, false), child: const Text('Cancel')),
          FilledButton(onPressed: () => Navigator.pop(ctx, true), child: const Text('Continue')),
        ],
      ),
    );
    return r ?? false;
  }

  Future<void> _deviceMenu(SavedDevice d) async {
    final action = await showModalBottomSheet<String>(
      context: context,
      showDragHandle: true,
      builder: (ctx) => SafeArea(
        child: Column(mainAxisSize: MainAxisSize.min, children: [
          if (d.features.contains('status') || d.macs.isNotEmpty)
            ListTile(
              leading: const Icon(Icons.power_settings_new),
              title: const Text('Status, lock, sleep, wake up…'),
              onTap: () => Navigator.pop(ctx, 'power'),
            ),
          ListTile(
            leading: const Icon(Icons.edit_outlined),
            title: const Text('Rename'),
            onTap: () => Navigator.pop(ctx, 'rename'),
          ),
          ListTile(
            leading: const Icon(Icons.lan_outlined),
            title: const Text('Edit address'),
            subtitle: Text('${d.host}:${d.port}'),
            onTap: () => Navigator.pop(ctx, 'address'),
          ),
          ListTile(
            leading: const Icon(Icons.public),
            title: const Text('From anywhere'),
            subtitle: Text(d.publicHost ?? 'Off. Turn on "Access from anywhere" in the computer\'s window.'),
          ),
          ListTile(
            leading: Icon(Icons.delete_outline, color: Theme.of(ctx).colorScheme.error),
            title: Text('Forget', style: TextStyle(color: Theme.of(ctx).colorScheme.error)),
            onTap: () => Navigator.pop(ctx, 'forget'),
          ),
        ]),
      ),
    );
    if (!mounted) return;
    switch (action) {
      case 'power':
        _open(d, GoTo.power);
      case 'rename':
        final name = await _prompt('Rename', d.name);
        if (name != null && name.trim().isNotEmpty) {
          d.name = name.trim();
          await store.update(d);
        }
      case 'address':
        final addr = await _prompt('Address (host:port)', '${d.host}:${d.port}');
        if (addr != null) {
          final i = addr.lastIndexOf(':');
          final port = i > 0 ? int.tryParse(addr.substring(i + 1)) : null;
          d.host = (port != null ? addr.substring(0, i) : addr).trim();
          if (port != null) d.port = port;
          await store.update(d);
        }
      case 'forget':
        if (await _confirm('Forget ${d.name}?', 'You will need the PIN to connect again.')) {
          await store.remove(d.id);
        }
    }
  }

  Future<String?> _prompt(String title, String initial) {
    final ctrl = TextEditingController(text: initial);
    return showDialog<String>(
      context: context,
      builder: (ctx) => AlertDialog(
        title: Text(title),
        content: TextField(controller: ctrl, autofocus: true),
        actions: [
          TextButton(onPressed: () => Navigator.pop(ctx), child: const Text('Cancel')),
          FilledButton(onPressed: () => Navigator.pop(ctx, ctrl.text), child: const Text('Save')),
        ],
      ),
    );
  }

  // ------------------------------------------------------------- build

  @override
  Widget build(BuildContext context) {
    final text = Theme.of(context).textTheme;
    return Scaffold(
      floatingActionButton: FloatingActionButton.extended(
        onPressed: _scan,
        icon: const Icon(Icons.add),
        label: const Text('Add computer'),
      ),
      body: ListenableBuilder(
        listenable: Listenable.merge([store, discovery, hub, transfers]),
        builder: (context, _) {
          final saved = store.devices;
          final savedIds = saved.map((d) => d.id).toSet();
          final nearby = discovery.agents.where((a) => !savedIds.contains(a.id)).toList();
          final questions = hub.messages.where((m) => m.open).toList();
          final messages = hub.messages.where((m) => !m.open).toList();

          return RefreshIndicator(
            onRefresh: discovery.restart,
            child: CustomScrollView(slivers: [
              SliverAppBar.large(
                title: const Text('Remote Work'),
                actions: [
                  IconButton(
                    tooltip: hub.background ? 'Background messages: on' : 'Background messages: off',
                    onPressed: _backgroundSheet,
                    icon: Icon(hub.background ? Icons.notifications_active_outlined : Icons.notifications_off_outlined),
                  ),
                  IconButton(
                    tooltip: 'Scan network',
                    onPressed: discovery.restart,
                    icon: const Icon(Icons.radar),
                  ),
                ],
              ),
              if (saved.isEmpty && nearby.isEmpty)
                SliverFillRemaining(
                  hasScrollBody: false,
                  child: _EmptyState(onAdd: _scan),
                ),
              if (questions.isNotEmpty) ...[
                _header(text, 'Waiting for your answer'),
                SliverList.list(children: [
                  for (final m in questions)
                    QuestionCard(key: ValueKey((m.deviceId, m.id)), hub: hub, message: m, onTap: () => _showMessage(m)),
                ]),
              ],
              if (saved.isNotEmpty) ...[
                _header(text, 'My computers'),
                SliverList.builder(
                  itemCount: saved.length,
                  itemBuilder: (_, i) {
                    final d = saved[i];
                    final link = hub.stateOf(d.id);
                    final where = discovery.byId(d.id) != null
                        ? 'On this network'
                        : hub.viaInternet(d.id)
                            ? 'Over the internet'
                            : d.host;
                    return _DeviceCard(
                      name: d.name,
                      os: d.os,
                      subtitle: switch (link) {
                        LinkState.listening => '$where · listening for messages',
                        LinkState.unpaired => 'Pair again to connect',
                        _ => where,
                      },
                      online: discovery.byId(d.id) != null || link == LinkState.listening,
                      onTap: () => _open(d, GoTo.screen),
                      onMore: () => _deviceMenu(d),
                      actions: [
                        if (d.features.contains('terminal')) (Icons.terminal, 'Terminal', () => _open(d, GoTo.terminal)),
                        if (d.features.contains('files')) (Icons.folder_outlined, 'Files', () => _open(d, GoTo.files)),
                        if (d.features.contains('system'))
                          (Icons.power_settings_new, 'Power', () => _open(d, GoTo.power)),
                      ],
                    );
                  },
                ),
              ],
              if (nearby.isNotEmpty) ...[
                _header(text, 'Nearby — tap to pair'),
                SliverList.builder(
                  itemCount: nearby.length,
                  itemBuilder: (_, i) {
                    final a = nearby[i];
                    return _DeviceCard(
                      name: a.name,
                      os: a.os,
                      subtitle: a.hosts.first,
                      online: true,
                      onTap: () => _scan(nearby: a),
                    );
                  },
                ),
              ],
              if (transfers.all.isNotEmpty) ...[
                _header(text, 'Files', action: 'Clear', onAction: transfers.clearFinished),
                SliverToBoxAdapter(child: TransferList(transfers: transfers)),
              ],
              if (messages.isNotEmpty) ...[
                _header(text, 'Messages', action: 'Clear', onAction: hub.clearMessages),
                SliverList.builder(
                  itemCount: math.min(messages.length, 30),
                  itemBuilder: (_, i) => MessageTile(
                    message: messages[i],
                    onTap: () => _showMessage(messages[i]),
                    onDownload: () => _download(messages[i]),
                  ),
                ),
              ],
              const SliverToBoxAdapter(child: SizedBox(height: 96)),
            ]),
          );
        },
      ),
    );
  }

  void _backgroundSheet() {
    const commands = [
      ('rw notify "Task 1 done" "details"', 'A message on this phone'),
      ('rw ask "Deploy now?" -o Yes -o Later', 'A question: it waits for your answer and prints it'),
      ('rw run -- make all', 'Runs a command, and tells you how it ended'),
      ('rw send report.pdf', 'A file to download here'),
      ('rw connect claude', 'Claude Code asks you here while you are away from the computer'),
    ];
    showModalBottomSheet<void>(
      context: context,
      showDragHandle: true,
      isScrollControlled: true,
      useSafeArea: true,
      builder: (ctx) => ListenableBuilder(
        listenable: hub,
        builder: (ctx, _) => SafeArea(
          child: SingleChildScrollView(
            padding: const EdgeInsets.fromLTRB(8, 0, 8, 16),
            child: Column(mainAxisSize: MainAxisSize.min, crossAxisAlignment: CrossAxisAlignment.start, children: [
              SwitchListTile(
                value: hub.background,
                onChanged: hub.setBackground,
                title: const Text('Messages in the background'),
                subtitle: const Text(
                  'Stay connected while the app is closed, so messages and questions arrive as '
                  'notifications. Uses almost no data; Android shows a small permanent notification.',
                ),
              ),
              Padding(
                padding: const EdgeInsets.fromLTRB(16, 16, 16, 4),
                child: Text('On the computer, in a terminal', style: Theme.of(ctx).textTheme.titleSmall),
              ),
              for (final (command, does) in commands)
                ListTile(
                  dense: true,
                  title: Text(command, style: const TextStyle(fontFamily: 'monospace')),
                  subtitle: Text(does),
                ),
            ]),
          ),
        ),
      ),
    );
  }

  Widget _header(TextTheme text, String title, {String? action, VoidCallback? onAction}) => SliverPadding(
        padding: EdgeInsets.fromLTRB(20, 16, 8, action == null ? 8 : 0),
        sliver: SliverToBoxAdapter(
          child: Row(children: [
            Expanded(
              child: Text(title, style: text.titleSmall?.copyWith(color: Theme.of(context).colorScheme.primary)),
            ),
            if (action != null) TextButton(onPressed: onAction, child: Text(action)),
          ]),
        ),
      );
}

IconData _osIcon(String os) => switch (os) {
      'macos' => Icons.laptop_mac,
      'windows' => Icons.desktop_windows_outlined,
      _ => Icons.computer,
    };

class _DeviceCard extends StatelessWidget {
  const _DeviceCard({
    required this.name,
    required this.os,
    required this.subtitle,
    required this.online,
    required this.onTap,
    this.onMore,
    this.actions = const [],
  });

  final String name, os, subtitle;
  final bool online;
  final VoidCallback onTap;
  final VoidCallback? onMore;

  /// What can be opened besides the screen.
  final List<(IconData, String, VoidCallback)> actions;

  @override
  Widget build(BuildContext context) {
    final scheme = Theme.of(context).colorScheme;
    return Padding(
      padding: const EdgeInsets.symmetric(horizontal: 16, vertical: 5),
      child: Card.filled(
        clipBehavior: Clip.antiAlias,
        child: InkWell(
          onTap: onTap,
          onLongPress: onMore,
          child: Column(children: [
            Padding(
              padding: EdgeInsets.fromLTRB(16, 14, 8, actions.isEmpty ? 14 : 4),
              child: Row(children: [
                Stack(clipBehavior: Clip.none, children: [
                  CircleAvatar(
                    radius: 24,
                    backgroundColor: scheme.primaryContainer,
                    child: Icon(_osIcon(os), color: scheme.onPrimaryContainer),
                  ),
                  if (online)
                    Positioned(
                      right: -1,
                      bottom: -1,
                      child: Container(
                        width: 14,
                        height: 14,
                        decoration: BoxDecoration(
                          color: Colors.greenAccent.shade400,
                          shape: BoxShape.circle,
                          border: Border.all(color: scheme.surfaceContainerHighest, width: 2.5),
                        ),
                      ),
                    ),
                ]),
                const SizedBox(width: 16),
                Expanded(
                  child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
                    Text(name, style: Theme.of(context).textTheme.titleMedium, overflow: TextOverflow.ellipsis),
                    const SizedBox(height: 2),
                    Text(subtitle, style: Theme.of(context).textTheme.bodySmall),
                  ]),
                ),
                if (onMore != null)
                  IconButton(onPressed: onMore, icon: const Icon(Icons.more_vert))
                else
                  const Padding(padding: EdgeInsets.all(12), child: Icon(Icons.chevron_right)),
              ]),
            ),
            if (actions.isNotEmpty)
              Padding(
                padding: const EdgeInsets.fromLTRB(8, 0, 8, 6),
                child: Row(children: [
                  for (final (icon, label, run) in actions)
                    Expanded(child: TextButton.icon(onPressed: run, icon: Icon(icon, size: 18), label: Text(label))),
                ]),
              ),
          ]),
        ),
      ),
    );
  }
}

class _EmptyState extends StatelessWidget {
  const _EmptyState({required this.onAdd});
  final VoidCallback onAdd;

  @override
  Widget build(BuildContext context) {
    final scheme = Theme.of(context).colorScheme;
    final text = Theme.of(context).textTheme;
    return Padding(
      padding: const EdgeInsets.all(32),
      child: Column(mainAxisAlignment: MainAxisAlignment.center, children: [
        Icon(Icons.devices_outlined, size: 72, color: scheme.primary),
        const SizedBox(height: 20),
        Text('No computers yet', style: text.headlineSmall),
        const SizedBox(height: 8),
        Text(
          'Run the agent on your computer. It will appear here automatically when you are on the same Wi-Fi, '
          'or you can scan its QR code.',
          textAlign: TextAlign.center,
          style: text.bodyMedium?.copyWith(color: scheme.onSurfaceVariant),
        ),
        const SizedBox(height: 24),
        FilledButton.icon(
          onPressed: onAdd,
          icon: const Icon(Icons.qr_code_scanner),
          label: const Text('Scan QR code'),
        ),
      ]),
    );
  }
}

class _PairDialog extends StatefulWidget {
  const _PairDialog({this.host, this.port, this.title});
  final String? host;
  final int? port;
  final String? title;

  @override
  State<_PairDialog> createState() => _PairDialogState();
}

class _PairDialogState extends State<_PairDialog> {
  late final _host = TextEditingController(text: widget.host ?? '');
  late final _port = TextEditingController(text: '${widget.port ?? 47800}');
  final _pin = TextEditingController();

  bool get _valid =>
      _host.text.trim().isNotEmpty && int.tryParse(_port.text) != null && _pin.text.trim().length == 6;

  @override
  Widget build(BuildContext context) {
    final knownHost = widget.host != null;
    return AlertDialog(
      title: Text(widget.title ?? 'Add computer'),
      content: Column(mainAxisSize: MainAxisSize.min, children: [
        if (!knownHost) ...[
          TextField(
            controller: _host,
            decoration: const InputDecoration(labelText: 'IP address', hintText: '192.168.1.20'),
            keyboardType: TextInputType.url,
            onChanged: (_) => setState(() {}),
          ),
          const SizedBox(height: 8),
          TextField(
            controller: _port,
            decoration: const InputDecoration(labelText: 'Port'),
            keyboardType: TextInputType.number,
            onChanged: (_) => setState(() {}),
          ),
          const SizedBox(height: 8),
        ],
        TextField(
          controller: _pin,
          autofocus: knownHost,
          decoration: const InputDecoration(labelText: 'PIN', hintText: 'Shown on the computer'),
          keyboardType: TextInputType.number,
          maxLength: 6,
          style: const TextStyle(fontSize: 22, letterSpacing: 6),
          onChanged: (_) => setState(() {}),
        ),
      ]),
      actions: [
        TextButton(onPressed: () => Navigator.pop(context), child: const Text('Cancel')),
        FilledButton(
          onPressed: _valid
              ? () => Navigator.pop(
                    context,
                    PairingCode(host: _host.text.trim(), port: int.parse(_port.text), pin: _pin.text.trim()),
                  )
              : null,
          child: const Text('Connect'),
        ),
      ],
    );
  }
}
