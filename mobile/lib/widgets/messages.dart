import 'dart:io';
import 'dart:math' as math;

import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import '../models/computer.dart';
import '../models/traffic.dart';
import '../services/message_hub.dart';

String _clock(int ts) {
  final t = DateTime.fromMillisecondsSinceEpoch(ts);
  final now = DateTime.now();
  final hm = '${t.hour.toString().padLeft(2, '0')}:${t.minute.toString().padLeft(2, '0')}';
  return now.difference(t).inHours < 20 && now.day == t.day ? hm : '${t.day}/${t.month} $hm';
}

/// The ways to answer a question: a button for each choice, or a text field.
class AnswerBox extends StatefulWidget {
  const AnswerBox({super.key, required this.hub, required this.message, this.onAnswered});
  final MessageHub hub;
  final HubMessage message;
  final VoidCallback? onAnswered;

  @override
  State<AnswerBox> createState() => _AnswerBoxState();
}

class _AnswerBoxState extends State<AnswerBox> {
  final _text = TextEditingController();

  @override
  void dispose() {
    _text.dispose();
    super.dispose();
  }

  void _answer(String text) {
    if (text.trim().isEmpty) return;
    HapticFeedback.selectionClick();
    widget.hub.answer(widget.message, text);
    widget.onAnswered?.call();
  }

  @override
  Widget build(BuildContext context) {
    final ask = widget.message.ask!;
    final pending = widget.hub.pendingAnswer(widget.message);
    if (pending != null) {
      final listening = widget.hub.stateOf(widget.message.deviceId) == LinkState.listening;
      return Row(children: [
        const SizedBox.square(dimension: 16, child: CircularProgressIndicator(strokeWidth: 2)),
        const SizedBox(width: 12),
        Expanded(
          child: Text(listening
              ? 'Sending "$pending"…'
              : '"$pending" is sent as soon as ${widget.message.deviceName} can be reached.'),
        ),
      ]);
    }
    return Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
      if (ask.options.isNotEmpty)
        Wrap(spacing: 8, runSpacing: 4, children: [
          for (final (i, o) in ask.options.indexed)
            i == 0
                ? FilledButton(onPressed: () => _answer(o), child: Text(o))
                : FilledButton.tonal(onPressed: () => _answer(o), child: Text(o)),
        ]),
      if (ask.freeText)
        TextField(
          controller: _text,
          minLines: 1,
          maxLines: 5,
          textInputAction: TextInputAction.send,
          keyboardType: TextInputType.text,
          onSubmitted: _answer,
          decoration: InputDecoration(
            hintText: ask.options.isEmpty ? 'Your answer' : 'Or write something else',
            suffixIcon: IconButton(
              tooltip: 'Send',
              onPressed: () => _answer(_text.text),
              icon: const Icon(Icons.send),
            ),
          ),
        ),
    ]);
  }
}

/// A question that waits, with everything needed to answer it.
class QuestionCard extends StatelessWidget {
  const QuestionCard({super.key, required this.hub, required this.message, required this.onTap});
  final MessageHub hub;
  final HubMessage message;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    final text = Theme.of(context).textTheme;
    final scheme = Theme.of(context).colorScheme;
    return Padding(
      padding: const EdgeInsets.symmetric(horizontal: 16, vertical: 5),
      child: Card.outlined(
        clipBehavior: Clip.antiAlias,
        shape: RoundedRectangleBorder(
          side: BorderSide(color: scheme.primary, width: 1.5),
          borderRadius: BorderRadius.circular(12),
        ),
        child: InkWell(
          onTap: onTap,
          child: Padding(
            padding: const EdgeInsets.all(16),
            child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
              Row(children: [
                Icon(Icons.help_outline, size: 18, color: scheme.primary),
                const SizedBox(width: 8),
                Expanded(child: Text(message.deviceName, style: text.labelMedium, overflow: TextOverflow.ellipsis)),
                Text(_clock(message.ts), style: text.bodySmall),
              ]),
              const SizedBox(height: 8),
              Text(message.title, style: text.titleMedium),
              if (message.body.isNotEmpty) ...[
                const SizedBox(height: 4),
                Text(message.body, maxLines: 8, overflow: TextOverflow.ellipsis),
              ],
              if (message.image != null) ...[
                const SizedBox(height: 10),
                MessagePicture(path: message.image!, height: 140),
              ],
              const SizedBox(height: 12),
              AnswerBox(hub: hub, message: message),
            ]),
          ),
        ),
      ),
    );
  }
}

class MessagePicture extends StatelessWidget {
  const MessagePicture({super.key, required this.path, this.height});
  final String path;
  final double? height;

  @override
  Widget build(BuildContext context) => ClipRRect(
        borderRadius: BorderRadius.circular(8),
        child: Image.file(
          File(path),
          height: height,
          width: double.infinity,
          fit: height == null ? BoxFit.contain : BoxFit.cover,
          alignment: Alignment.topCenter,
          // The system may have cleaned up.
          errorBuilder: (_, _, _) => const SizedBox.shrink(),
        ),
      );
}

class MessageTile extends StatelessWidget {
  const MessageTile({super.key, required this.message, required this.onTap, this.onDownload});
  final HubMessage message;
  final VoidCallback onTap;
  final VoidCallback? onDownload;

  @override
  Widget build(BuildContext context) {
    final scheme = Theme.of(context).colorScheme;
    final ask = message.ask;
    final outcome = ask == null
        ? null
        : ask.answer == null
            ? 'Not answered'
            : 'Answer: ${ask.answer}';
    return ListTile(
      onTap: onTap,
      contentPadding: const EdgeInsets.only(left: 20, right: 12),
      leading: CircleAvatar(
        radius: 18,
        backgroundColor: scheme.secondaryContainer,
        child: Icon(
          message.file != null
              ? Icons.attach_file
              : message.image != null
                  ? Icons.image_outlined
                  : ask != null
                      ? Icons.question_answer_outlined
                      : Icons.notifications_outlined,
          size: 18,
          color: scheme.onSecondaryContainer,
        ),
      ),
      title: Text(message.title, maxLines: 2, overflow: TextOverflow.ellipsis),
      subtitle: Text(
        [if (message.body.isNotEmpty) message.body, ?outcome, message.deviceName].join('\n'),
        maxLines: 4,
        overflow: TextOverflow.ellipsis,
      ),
      trailing: Row(mainAxisSize: MainAxisSize.min, children: [
        Text(_clock(message.ts), style: Theme.of(context).textTheme.bodySmall),
        if (message.file != null) IconButton(tooltip: 'Download', onPressed: onDownload, icon: const Icon(Icons.download)),
      ]),
    );
  }
}

/// All of a message, and what can be done with it.
class MessageSheet extends StatelessWidget {
  const MessageSheet({super.key, required this.hub, required this.message, required this.onDownload, required this.canTerminal});
  final MessageHub hub;
  final HubMessage message;
  final VoidCallback onDownload;
  final bool canTerminal;

  static Future<GoTo?> show(
    BuildContext context, {
    required MessageHub hub,
    required HubMessage message,
    required VoidCallback onDownload,
    required bool canTerminal,
  }) =>
      showModalBottomSheet<GoTo>(
        context: context,
        isScrollControlled: true,
        showDragHandle: true,
        useSafeArea: true,
        builder: (_) => MessageSheet(hub: hub, message: message, onDownload: onDownload, canTerminal: canTerminal),
      );

  void _openPicture(BuildContext context) => Navigator.of(context).push(MaterialPageRoute<void>(
        builder: (_) => Scaffold(
          backgroundColor: Colors.black,
          appBar: AppBar(backgroundColor: Colors.black, foregroundColor: Colors.white, title: Text(message.title)),
          body: InteractiveViewer(maxScale: 10, child: Center(child: MessagePicture(path: message.image!))),
        ),
      ));

  @override
  Widget build(BuildContext context) {
    final text = Theme.of(context).textTheme;
    final m = message;
    return ListenableBuilder(
      listenable: hub,
      builder: (context, _) => SingleChildScrollView(
        padding: EdgeInsets.fromLTRB(20, 0, 20, 16 + math.max(MediaQuery.viewInsetsOf(context).bottom, MediaQuery.paddingOf(context).bottom)),
        child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
          Text(m.title, style: text.titleLarge),
          const SizedBox(height: 2),
          Text('${m.deviceName} · ${_clock(m.ts)}', style: text.bodySmall),
          if (m.body.isNotEmpty) ...[
            const SizedBox(height: 12),
            SelectableText(m.body),
          ],
          if (m.image != null) ...[
            const SizedBox(height: 12),
            GestureDetector(onTap: () => _openPicture(context), child: MessagePicture(path: m.image!)),
          ],
          if (m.file case final file?) ...[
            const SizedBox(height: 12),
            FilledButton.icon(
              onPressed: () {
                Navigator.pop(context);
                onDownload();
              },
              icon: const Icon(Icons.download),
              label: Text('Download ${file.name} (${formatBytes(file.size)})'),
            ),
          ],
          if (m.open) ...[
            const SizedBox(height: 16),
            AnswerBox(hub: hub, message: m, onAnswered: () => Navigator.pop(context)),
          ] else if (m.ask != null) ...[
            const SizedBox(height: 12),
            Text(m.ask!.answer == null ? 'Nobody waits for an answer anymore.' : 'Answer: ${m.ask!.answer}', style: text.titleSmall),
          ],
          const SizedBox(height: 16),
          Wrap(spacing: 4, children: [
            TextButton.icon(
              onPressed: () => Navigator.pop(context, GoTo.screen),
              icon: const Icon(Icons.desktop_windows_outlined, size: 18),
              label: const Text('Show the screen'),
            ),
            if (canTerminal)
              TextButton.icon(
                onPressed: () => Navigator.pop(context, GoTo.terminal),
                icon: const Icon(Icons.terminal, size: 18),
                label: const Text('Terminal'),
              ),
            TextButton.icon(
              onPressed: () {
                Clipboard.setData(ClipboardData(text: [m.title, if (m.body.isNotEmpty) m.body].join('\n')));
                Navigator.pop(context);
              },
              icon: const Icon(Icons.content_copy, size: 18),
              label: const Text('Copy'),
            ),
            if (!m.open)
              TextButton.icon(
                onPressed: () {
                  hub.remove(m);
                  Navigator.pop(context);
                },
                icon: const Icon(Icons.delete_outline, size: 18),
                label: const Text('Delete'),
              ),
          ]),
        ]),
      ),
    );
  }
}
