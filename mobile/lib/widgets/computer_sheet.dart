import 'dart:async';

import 'package:material_ui/material_ui.dart';

import '../models/device.dart';
import '../models/traffic.dart';
import '../services/agent_connection.dart';
import '../services/computers.dart';

/// `3 days`, `5 h 12 min`, `8 min`.
String formatUptime(Duration d) => d.inDays >= 2
    ? '${d.inDays} days'
    : d.inHours >= 1
        ? '${d.inHours} h ${d.inMinutes % 60} min'
        : '${d.inMinutes} min';

/// How a computer is doing, and locking it, sending it to sleep, waking it up…
class ComputerSheet extends StatefulWidget {
  const ComputerSheet({super.key, required this.device, required this.computers});
  final SavedDevice device;
  final Computers computers;

  @override
  State<ComputerSheet> createState() => _ComputerSheetState();
}

class _ComputerSheetState extends State<ComputerSheet> {
  AgentConnection? _conn;
  String? _problem, _note;
  Timer? _again;
  String? _running;
  bool _waking = false;

  SavedDevice get d => widget.device;

  @override
  void initState() {
    super.initState();
    _connect();
  }

  @override
  void dispose() {
    _again?.cancel();
    _conn?.close();
    super.dispose();
  }

  Future<void> _connect() async {
    _again?.cancel();
    try {
      final c = await widget.computers.connect(d, tools: true);
      if (!mounted) return c.close();
      c
        ..status.addListener(_onStatus)
        ..errors.listen(_onError)
        ..getStatus();
      c.closed.then((_) {
        if (!mounted || _conn != c) return;
        setState(() => _conn = null);
        _again = Timer(const Duration(seconds: 3), _connect);
      });
      setState(() {
        _conn = c;
        _problem = null;
        if (_waking) _note = 'It is awake.';
        _waking = false;
      });
      _again = Timer.periodic(const Duration(seconds: 3), (_) => c.getStatus());
    } catch (e) {
      if (!mounted) return;
      setState(() => _problem = '$e');
      _again = Timer(const Duration(seconds: 3), _connect);
    }
  }

  void _onStatus() {
    if (!mounted) return;
    setState(() {
      if (_running case final done?) _note = done;
      _running = null;
    });
  }

  void _onError(String message) {
    if (!mounted) return;
    setState(() {
      _note = message;
      _running = null;
    });
  }

  Future<void> _do(String action, String done, {String? sure}) async {
    if (sure != null) {
      final yes = await showDialog<bool>(
        context: context,
        builder: (ctx) => AlertDialog(
          title: Text('$sure ${d.name}?'),
          content: const Text('Programs are closed, and what is not saved may be lost.'),
          actions: [
            TextButton(onPressed: () => Navigator.pop(ctx, false), child: const Text('Cancel')),
            FilledButton(onPressed: () => Navigator.pop(ctx, true), child: Text(sure)),
          ],
        ),
      );
      if (yes != true || !mounted) return;
    }
    if (_conn == null) return;
    setState(() {
      _running = done;
      _note = null;
    });
    _conn!.system(action);
  }

  Future<void> _wake() async {
    setState(() {
      _waking = true;
      _note = null;
    });
    try {
      await Computers.wake(d);
    } catch (_) {
      if (mounted) setState(() => _note = 'This phone could not send the signal. Is Wi-Fi on?');
    }
    // It takes a moment to come back.
    await Future<void>.delayed(const Duration(seconds: 40));
    if (!mounted || _conn != null || !_waking) return;
    setState(() {
      _waking = false;
      _note = 'No answer yet. Waking up works from the same network, and only if "Wake on LAN" is on in the '
          "computer's settings (often in the BIOS too).";
    });
  }

  @override
  Widget build(BuildContext context) {
    final text = Theme.of(context).textTheme;
    final scheme = Theme.of(context).colorScheme;
    final s = _conn?.status.value;
    final busy = _running != null;
    final on = _conn != null && !busy;

    Widget action(IconData icon, String label, VoidCallback run) => SizedBox(
          width: 104,
          child: TextButton(
            onPressed: on ? run : null,
            style: TextButton.styleFrom(padding: const EdgeInsets.symmetric(vertical: 10)),
            child: Column(children: [Icon(icon), const SizedBox(height: 4), Text(label, textAlign: TextAlign.center)]),
          ),
        );

    return SafeArea(
      child: SingleChildScrollView(
        padding: const EdgeInsets.fromLTRB(20, 0, 20, 16),
        child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
          Text(d.name, style: text.titleLarge),
          const SizedBox(height: 12),
          if (_conn == null)
            Row(children: [
              if (_problem == null || _waking)
                const SizedBox.square(dimension: 18, child: CircularProgressIndicator(strokeWidth: 2))
              else
                Icon(Icons.cloud_off, size: 20, color: scheme.error),
              const SizedBox(width: 12),
              Expanded(
                child: Text(_waking
                    ? 'Waking it up…'
                    : _problem == null
                        ? 'Connecting…'
                        : 'It is off, asleep, or can not be reached.\n$_problem'),
              ),
            ])
          else if (s == null)
            const LinearProgressIndicator()
          else ...[
            _Bar('Processor', s.cpu / 100, '${s.cpu.round()}%'),
            if (s.memoryTotal > 0)
              _Bar('Memory', s.memoryUsed / s.memoryTotal, '${formatBytes(s.memoryUsed)} of ${formatBytes(s.memoryTotal)}'),
            if (s.diskTotal > 0)
              _Bar('Disk', 1 - s.diskFree / s.diskTotal, '${formatBytes(s.diskFree)} free'),
            if (s.battery case final b?) _Bar('Battery', b / 100, '${b.round()}%${s.charging ? ', charging' : ''}', low: true),
            const SizedBox(height: 4),
            Text('On for ${formatUptime(s.uptime)}', style: text.bodySmall),
          ],
          if (_conn == null && d.macs.isNotEmpty && !_waking) ...[
            const SizedBox(height: 16),
            FilledButton.icon(onPressed: _wake, icon: const Icon(Icons.power_settings_new), label: const Text('Wake it up')),
          ],
          if (_note case final note?) ...[
            const SizedBox(height: 12),
            Text(note, style: TextStyle(color: scheme.primary)),
          ],
          const Divider(height: 28),
          Wrap(children: [
            action(Icons.lock_outline, 'Lock', () => _do('lock', 'It is locked.')),
            action(Icons.tv_off_outlined, 'Screen off', () => _do('screen_off', 'The screen is off.')),
            action(Icons.bedtime_outlined, 'Sleep', () => _do('sleep', 'It goes to sleep.')),
            action(Icons.restart_alt, 'Restart', () => _do('restart', 'It restarts.', sure: 'Restart')),
            action(Icons.power_settings_new, 'Shut down', () => _do('shut_down', 'It shuts down.', sure: 'Shut down')),
          ]),
        ]),
      ),
    );
  }
}

class _Bar extends StatelessWidget {
  const _Bar(this.label, this.value, this.text, {this.low = false});
  final String label, text;
  final double value;

  /// Little is bad, not much.
  final bool low;

  @override
  Widget build(BuildContext context) {
    final scheme = Theme.of(context).colorScheme;
    final bad = low ? value < 0.15 : value > 0.9;
    return Padding(
      padding: const EdgeInsets.symmetric(vertical: 5),
      child: Row(children: [
        SizedBox(width: 82, child: Text(label)),
        Expanded(
          child: LinearProgressIndicator(value: value.clamp(0, 1), color: bad ? scheme.error : null, minHeight: 6),
        ),
        SizedBox(width: 130, child: Text(text, textAlign: TextAlign.end, style: Theme.of(context).textTheme.bodySmall)),
      ]),
    );
  }
}
