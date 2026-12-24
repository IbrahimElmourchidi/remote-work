import 'package:flutter/services.dart';
import 'package:material_ui/material_ui.dart';

import '../services/agent_connection.dart';

/// Keys a phone keyboard doesn't have: Esc, arrows, shortcuts, F-keys.
class KeysSheet extends StatelessWidget {
  const KeysSheet({super.key, required this.conn});
  final AgentConnection conn;

  @override
  Widget build(BuildContext context) {
    final text = Theme.of(context).textTheme;

    Widget key(String label, Object k, [List<String> mods = const []]) => _KeyButton(
          label: label,
          onTap: () {
            HapticFeedback.selectionClick();
            conn.key(k, mods);
          },
        );

    Widget section(String title, List<Widget> keys) => Padding(
          padding: const EdgeInsets.only(bottom: 14),
          child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
            Text(title, style: text.labelLarge),
            const SizedBox(height: 8),
            Wrap(spacing: 8, runSpacing: 8, children: keys),
          ]),
        );

    return SafeArea(
      child: SingleChildScrollView(
        padding: const EdgeInsets.fromLTRB(16, 0, 16, 16),
        child: Column(crossAxisAlignment: CrossAxisAlignment.start, children: [
          section('Keys', [
            key('Esc', 'escape'),
            key('Tab', 'tab'),
            key('Enter', 'enter'),
            key('⌫', 'backspace'),
            key('Del', 'delete'),
            key('Win / ⌘', 'meta'),
            key('Home', 'home'),
            key('End', 'end'),
            key('PgUp', 'page_up'),
            key('PgDn', 'page_down'),
            if (conn.has('media_keys')) key('Print Screen', 'print_screen'),
          ]),
          section('Arrows', [
            key('←', 'left'),
            key('↑', 'up'),
            key('↓', 'down'),
            key('→', 'right'),
          ]),
          section('Shortcuts', [
            key('Copy', {'char': 'c'}, ['ctrl']),
            key('Paste', {'char': 'v'}, ['ctrl']),
            key('Cut', {'char': 'x'}, ['ctrl']),
            key('Terminal copy', {'char': 'c'}, ['ctrl', 'shift']),
            key('Terminal paste', {'char': 'v'}, ['ctrl', 'shift']),
            key('Undo', {'char': 'z'}, ['ctrl']),
            key('Select all', {'char': 'a'}, ['ctrl']),
            key('Save', {'char': 's'}, ['ctrl']),
            key('Find', {'char': 'f'}, ['ctrl']),
            key('Alt+Tab', 'tab', ['alt']),
            key('Close tab', {'char': 'w'}, ['ctrl']),
            key('Alt+F4', {'f': 4}, ['alt']),
          ]),
          if (conn.has('media_keys'))
            section('Music and video', [
              key('⏮', 'previous_track'),
              key('Play / Pause', 'play_pause'),
              key('⏭', 'next_track'),
              key('Volume −', 'volume_down'),
              key('Volume +', 'volume_up'),
              key('Mute', 'mute'),
            ]),
          section('Function keys', [
            for (var i = 1; i <= 12; i++) key('F$i', {'f': i}),
          ]),
        ]),
      ),
    );
  }
}

class _KeyButton extends StatelessWidget {
  const _KeyButton({required this.label, required this.onTap});
  final String label;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    return FilledButton.tonal(
      onPressed: onTap,
      style: FilledButton.styleFrom(
        minimumSize: const Size(56, 44),
        padding: const EdgeInsets.symmetric(horizontal: 14),
        shape: RoundedRectangleBorder(borderRadius: BorderRadius.circular(12)),
      ),
      child: Text(label),
    );
  }
}
