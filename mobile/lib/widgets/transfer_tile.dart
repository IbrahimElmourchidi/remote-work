import 'package:material_ui/material_ui.dart';

import '../models/traffic.dart';
import '../services/phone_files.dart';
import '../services/transfers.dart';

/// Files on their way, and what came of them.
class TransferList extends StatelessWidget {
  const TransferList({super.key, required this.transfers, this.deviceId, this.most = 4, this.atBottom = false});

  final Transfers transfers;

  /// Only those of this computer.
  final String? deviceId;
  final int most;

  /// Of the screen: keeps clear of the system's bar there.
  final bool atBottom;

  @override
  Widget build(BuildContext context) => ListenableBuilder(
        listenable: transfers,
        builder: (context, _) {
          final all = transfers.all.where((t) => deviceId == null || t.device.id == deviceId).toList();
          // The ones at work first.
          final sorted = [...all.where((t) => t.active), ...all.where((t) => !t.active)];
          final hidden = sorted.length - most;
          if (all.isEmpty) return const SizedBox.shrink();
          return SafeArea(
            top: false,
            bottom: atBottom,
            child: Column(mainAxisSize: MainAxisSize.min, children: [
            for (final t in sorted.take(most)) TransferTile(transfers: transfers, transfer: t),
            if (hidden > 0)
              Padding(
                padding: const EdgeInsets.only(bottom: 8),
                child: Text('and $hidden more', style: Theme.of(context).textTheme.bodySmall),
              ),
          ]),
          );
        },
      );
}

class TransferTile extends StatelessWidget {
  const TransferTile({super.key, required this.transfers, required this.transfer});
  final Transfers transfers;
  final Transfer transfer;

  Future<void> _open(BuildContext context) async {
    final messenger = ScaffoldMessenger.of(context);
    final ok = await PhoneFiles.open(transfer.saved!).catchError((_) => false);
    if (!ok) messenger.showSnackBar(SnackBar(content: Text('No app on this phone opens ${transfer.name}.')));
  }

  @override
  Widget build(BuildContext context) {
    final scheme = Theme.of(context).colorScheme;
    final t = transfer;
    final size = t.total > 0 ? '${formatBytes(t.done)} of ${formatBytes(t.total)}' : '';
    final about = switch (t.state) {
      TransferState.waiting => 'Waiting…',
      TransferState.running => t.done == 0 ? 'Starting…' : size,
      TransferState.failed => t.error ?? 'That did not work.',
      TransferState.cancelled => 'Cancelled',
      TransferState.done when t.upload => 'Now at ${t.result?.path ?? 'the computer'}',
      TransferState.done => t.saved == null ? 'Saved' : 'Saved in Downloads',
    };
    final failed = t.state == TransferState.failed;
    return ListTile(
      dense: true,
      contentPadding: const EdgeInsets.only(left: 20, right: 8),
      leading: Icon(
        failed
            ? Icons.error_outline
            : t.state == TransferState.done
                ? Icons.check_circle_outline
                : t.upload
                    ? Icons.upload
                    : Icons.download,
        color: failed ? scheme.error : scheme.primary,
      ),
      title: Text(t.name, maxLines: 1, overflow: TextOverflow.ellipsis),
      subtitle: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
        if (t.active)
          Padding(
            padding: const EdgeInsets.symmetric(vertical: 5),
            child: LinearProgressIndicator(value: t.done == 0 ? null : t.progress),
          ),
        Text(about, maxLines: 2, overflow: TextOverflow.ellipsis),
      ]),
      trailing: Row(mainAxisSize: MainAxisSize.min, children: [
        if (t.state == TransferState.done && t.saved != null && PhoneFiles.canPick)
          TextButton(onPressed: () => _open(context), child: const Text('Open')),
        if (failed) TextButton(onPressed: () => transfers.retry(t), child: const Text('Try again')),
        IconButton(
          tooltip: t.active ? 'Stop' : 'Remove from the list',
          onPressed: () => t.active ? transfers.cancel(t) : transfers.remove(t),
          icon: const Icon(Icons.close, size: 20),
        ),
      ]),
    );
  }
}
