import 'dart:async';
import 'dart:math' as math;

import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import '../models/device.dart';
import '../services/agent_connection.dart';
import '../services/device_store.dart';
import '../services/discovery.dart';
import '../services/message_hub.dart';
import '../services/notifier.dart';
import 'remote_screen.dart';
import 'scan_screen.dart';

class HomeScreen extends StatefulWidget {
  const HomeScreen({super.key, required this.store, required this.discovery, required this.hub});
  final DeviceStore store;
  final LanDiscovery discovery;
  final MessageHub hub;

  @override
  State<HomeScreen> createState() => _HomeScreenState();
}

class _HomeScreenState extends State<HomeScreen> {
  DeviceStore get store => widget.store;
  LanDiscovery get discovery => widget.discovery;
  MessageHub get hub => widget.hub;
  bool _inRemote = false;

  @override
  void initState() {
    super.initState();
    discovery.start();
    // Tapping a message opens that computer.
    Notifier.onTap = _openFromNotification;
    _lifecycle = AppLifecycleListener(onStateChange: _onLifecycle);
    _onLifecycle(WidgetsBinding.instance.lifecycleState);
  }

  @override
  void dispose() {
    _lifecycle.dispose();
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
    final id = await Notifier.launchDeviceId();
    await Notifier.requestPermission();
    if (id != null) _openFromNotification(id);
  }

  void _openFromNotification(String deviceId) {
    final d = store.byId(deviceId);
    if (d != null && !_inRemote && mounted) _connectSaved(d);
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

  Future<void> _openRemote(AgentConnection conn, SavedDevice d) async {
    _inRemote = true;
    await Navigator.of(context).push(
      MaterialPageRoute<void>(builder: (_) => RemoteScreen(conn: conn, reconnect: () => _connect(d))),
    );
    _inRemote = false;
    SystemChrome.setEnabledSystemUIMode(SystemUiMode.edgeToEdge);
  }

  Future<void> _connectSaved(SavedDevice d) async {
    AgentAuthException? authError;
    final conn = await _withProgress('Connecting to ${d.name}…', () async {
      try {
        return await _connect(d);
      } on AgentAuthException catch (e) {
        authError = e;
        rethrow;
      }
    });

    if (conn == null) {
      if (authError?.unknownToken == true && mounted) {
        final again = await _confirm('Pair again?',
            '${d.name} does not recognize this phone anymore. Enter the PIN shown on the computer to pair again.');
        if (again) {
          final e = d.endpoints(discovery.byId(d.id)).first;
          _pairManually(host: e.host, port: e.port);
        }
      }
      return;
    }
    if (mounted) await _openRemote(conn, d);
  }

  /// Opens a session with a saved computer, wherever it can be reached, and
  /// remembers what worked.
  Future<AgentConnection> _connect(SavedDevice d) async {
    final nearby = discovery.byId(d.id);
    Object? lastError;
    for (final endpoint in d.endpoints(nearby)) {
      final AgentConnection conn;
      try {
        conn = await AgentConnection.auth(
          endpoint,
          deviceId: d.id,
          token: d.token,
          lanTimeout: d.lanTimeout(nearby),
        );
      } on AgentAuthException {
        rethrow;
      } catch (e) {
        lastError = e;
        continue;
      }
      if (!endpoint.secure) {
        d
          ..host = endpoint.host
          ..port = endpoint.port;
      }
      d
        ..name = conn.device.name
        ..os = conn.device.os
        ..publicHost = conn.device.publicHost
        ..lastUsed = DateTime.now().millisecondsSinceEpoch;
      conn.onPublicHost = (h) => store.setPublicHost(d, h);
      await store.update(d);
      return conn;
    }
    throw lastError ?? AgentUnreachableException('Could not reach ${d.name}.');
  }

  Future<void> _pair(PairingCode code) async {
    final conn = await _withProgress('Pairing…', () async {
      try {
        return await AgentConnection.pair(lanEndpoint(code.host, code.port), pin: code.pin, key: code.key);
      } on AgentUnreachableException {
        // Phone on mobile data or another Wi-Fi: use the internet address from the QR code.
        if (code.publicHost == null || code.key == null) rethrow;
        return AgentConnection.pair(internetEndpoint(code.publicHost!), pin: '', key: code.key);
      }
    });
    if (conn == null) return;
    final device = SavedDevice(
      id: conn.device.id,
      name: conn.device.name,
      os: conn.device.os,
      host: code.host,
      port: code.port,
      token: conn.newToken!,
      lastUsed: DateTime.now().millisecondsSinceEpoch,
      publicHost: conn.device.publicHost,
    );
    conn.onPublicHost = (h) => store.setPublicHost(device, h);
    await store.upsert(device);
    if (!mounted) return;
    _toast('${conn.device.name} saved');
    await _openRemote(conn, device);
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
        listenable: Listenable.merge([store, discovery, hub]),
        builder: (context, _) {
          final saved = store.devices;
          final savedIds = saved.map((d) => d.id).toSet();
          final nearby = discovery.agents.where((a) => !savedIds.contains(a.id)).toList();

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
                      onTap: () => _connectSaved(d),
                      onMore: () => _deviceMenu(d),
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
              if (hub.messages.isNotEmpty) ...[
                SliverPadding(
                  padding: const EdgeInsets.fromLTRB(20, 16, 8, 0),
                  sliver: SliverToBoxAdapter(
                    child: Row(children: [
                      Expanded(
                        child: Text('Messages',
                            style: text.titleSmall?.copyWith(color: Theme.of(context).colorScheme.primary)),
                      ),
                      TextButton(onPressed: hub.clearMessages, child: const Text('Clear')),
                    ]),
                  ),
                ),
                SliverList.builder(
                  itemCount: math.min(hub.messages.length, 30),
                  itemBuilder: (_, i) => _MessageTile(
                    message: hub.messages[i],
                    onTap: () => _openFromNotification(hub.messages[i].deviceId),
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
    showModalBottomSheet<void>(
      context: context,
      showDragHandle: true,
      builder: (ctx) => ListenableBuilder(
        listenable: hub,
        builder: (ctx, _) => SafeArea(
          child: Padding(
            padding: const EdgeInsets.fromLTRB(8, 0, 8, 16),
            child: Column(mainAxisSize: MainAxisSize.min, children: [
              SwitchListTile(
                value: hub.background,
                onChanged: hub.setBackground,
                title: const Text('Messages in the background'),
                subtitle: const Text(
                  'Stay connected while the app is closed, so messages like "Task done" arrive as '
                  'notifications. Uses almost no data; Android shows a small permanent notification.',
                ),
              ),
              const ListTile(
                leading: Icon(Icons.terminal),
                title: Text('Send from the computer'),
                subtitle: Text('rw notify "Task 1 done" "details"'),
              ),
            ]),
          ),
        ),
      ),
    );
  }

  Widget _header(TextTheme text, String title) => SliverPadding(
        padding: const EdgeInsets.fromLTRB(20, 16, 20, 8),
        sliver: SliverToBoxAdapter(
          child: Text(title, style: text.titleSmall?.copyWith(color: Theme.of(context).colorScheme.primary)),
        ),
      );
}

class _DeviceCard extends StatelessWidget {
  const _DeviceCard({
    required this.name,
    required this.os,
    required this.subtitle,
    required this.online,
    required this.onTap,
    this.onMore,
  });

  final String name, os, subtitle;
  final bool online;
  final VoidCallback onTap;
  final VoidCallback? onMore;

  IconData get _icon => switch (os) {
        'macos' => Icons.laptop_mac,
        'windows' => Icons.desktop_windows_outlined,
        _ => Icons.computer,
      };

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
          child: Padding(
            padding: const EdgeInsets.fromLTRB(16, 14, 8, 14),
            child: Row(children: [
              Stack(clipBehavior: Clip.none, children: [
                CircleAvatar(
                  radius: 24,
                  backgroundColor: scheme.primaryContainer,
                  child: Icon(_icon, color: scheme.onPrimaryContainer),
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
        ),
      ),
    );
  }
}

class _MessageTile extends StatelessWidget {
  const _MessageTile({required this.message, required this.onTap});
  final HubMessage message;
  final VoidCallback onTap;

  String _when() {
    final t = DateTime.fromMillisecondsSinceEpoch(message.ts);
    final now = DateTime.now();
    final hm = '${t.hour.toString().padLeft(2, '0')}:${t.minute.toString().padLeft(2, '0')}';
    return now.difference(t).inHours < 20 && now.day == t.day ? hm : '${t.day}/${t.month} $hm';
  }

  @override
  Widget build(BuildContext context) {
    final scheme = Theme.of(context).colorScheme;
    return ListTile(
      onTap: onTap,
      contentPadding: const EdgeInsets.symmetric(horizontal: 20),
      leading: CircleAvatar(
        radius: 18,
        backgroundColor: scheme.secondaryContainer,
        child: Icon(Icons.notifications_outlined, size: 18, color: scheme.onSecondaryContainer),
      ),
      title: Text(message.title, maxLines: 2, overflow: TextOverflow.ellipsis),
      subtitle: Text(
        [if (message.body.isNotEmpty) message.body, message.deviceName].join('\n'),
        maxLines: 3,
        overflow: TextOverflow.ellipsis,
      ),
      trailing: Text(_when(), style: Theme.of(context).textTheme.bodySmall),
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
