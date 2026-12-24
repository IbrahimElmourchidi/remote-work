import 'dart:async';

import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

/// Ctrl, Alt… that stay pressed until the next key.
class StickyModifiers extends ValueNotifier<Set<String>> {
  StickyModifiers() : super(const {});

  void toggle(String m) => value = value.contains(m) ? ({...value}..remove(m)) : {...value, m};

  /// The ones that are on; turns them off.
  List<String> take() {
    final on = value.toList();
    if (on.isNotEmpty) value = const {};
    return on;
  }
}

typedef BarKey = ({String label, Object key, bool repeats});

BarKey barKey(String label, Object key, {bool repeats = false}) => (label: label, key: key, repeats: repeats);

/// A row of keys phone keyboards don't have, shown right above them.
class KeyBar extends StatelessWidget {
  const KeyBar({
    super.key,
    required this.modifiers,
    required this.modifierKeys,
    required this.keys,
    required this.onKey,
    this.leading = const [],
    this.trailing = const [],
  });

  final StickyModifiers modifiers;

  /// Label and protocol name.
  final List<(String, String)> modifierKeys;
  final List<BarKey> keys;
  final void Function(Object key) onKey;
  final List<Widget> leading, trailing;

  static const height = 46.0;

  @override
  Widget build(BuildContext context) {
    final scheme = Theme.of(context).colorScheme;
    return Material(
      color: scheme.surfaceContainer,
      child: SizedBox(
        height: height,
        child: Row(children: [
          ...leading,
          Expanded(
            child: ValueListenableBuilder(
              valueListenable: modifiers,
              builder: (context, on, _) => ListView(
                scrollDirection: Axis.horizontal,
                padding: const EdgeInsets.symmetric(horizontal: 4),
                children: [
                  for (final k in keys.take(2)) _Key(label: k.label, onTap: () => onKey(k.key), repeats: k.repeats),
                  for (final (label, name) in modifierKeys)
                    _Key(label: label, on: on.contains(name), onTap: () => modifiers.toggle(name)),
                  for (final k in keys.skip(2)) _Key(label: k.label, onTap: () => onKey(k.key), repeats: k.repeats),
                ],
              ),
            ),
          ),
          ...trailing,
        ]),
      ),
    );
  }
}

class _Key extends StatefulWidget {
  const _Key({required this.label, required this.onTap, this.on = false, this.repeats = false});
  final String label;
  final VoidCallback onTap;
  final bool on, repeats;

  @override
  State<_Key> createState() => _KeyState();
}

class _KeyState extends State<_Key> {
  Timer? _repeat;

  void _stop() => _repeat?.cancel();

  @override
  void dispose() {
    _stop();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final scheme = Theme.of(context).colorScheme;
    return Padding(
      padding: const EdgeInsets.symmetric(horizontal: 2, vertical: 5),
      child: Semantics(
        button: true,
        toggled: widget.on ? true : null,
        child: Material(
          color: widget.on ? scheme.primary : scheme.surfaceContainerHighest,
          borderRadius: BorderRadius.circular(8),
          clipBehavior: Clip.antiAlias,
          child: InkWell(
            // Must not take the focus from the text field, or the keyboard closes.
            canRequestFocus: false,
            onTap: () {
              HapticFeedback.selectionClick();
              widget.onTap();
            },
            onLongPress: widget.repeats
                ? () => _repeat = Timer.periodic(const Duration(milliseconds: 60), (_) => widget.onTap())
                : null,
            onLongPressUp: widget.repeats ? _stop : null,
            child: Container(
              constraints: const BoxConstraints(minWidth: 42),
              padding: const EdgeInsets.symmetric(horizontal: 10),
              alignment: Alignment.center,
              child: Text(widget.label, style: TextStyle(fontSize: 14, color: widget.on ? scheme.onPrimary : scheme.onSurface)),
            ),
          ),
        ),
      ),
    );
  }
}
