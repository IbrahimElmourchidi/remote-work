import 'package:flutter/services.dart';

/// Keys that have a name in the protocol.
final _named = <LogicalKeyboardKey, Object>{
  LogicalKeyboardKey.enter: 'enter',
  LogicalKeyboardKey.numpadEnter: 'enter',
  LogicalKeyboardKey.backspace: 'backspace',
  LogicalKeyboardKey.delete: 'delete',
  LogicalKeyboardKey.tab: 'tab',
  LogicalKeyboardKey.escape: 'escape',
  LogicalKeyboardKey.arrowUp: 'up',
  LogicalKeyboardKey.arrowDown: 'down',
  LogicalKeyboardKey.arrowLeft: 'left',
  LogicalKeyboardKey.arrowRight: 'right',
  LogicalKeyboardKey.home: 'home',
  LogicalKeyboardKey.end: 'end',
  LogicalKeyboardKey.pageUp: 'page_up',
  LogicalKeyboardKey.pageDown: 'page_down',
  LogicalKeyboardKey.insert: 'insert',
  LogicalKeyboardKey.printScreen: 'print_screen',
  for (final (i, k) in [
    LogicalKeyboardKey.f1, LogicalKeyboardKey.f2, LogicalKeyboardKey.f3, LogicalKeyboardKey.f4, //
    LogicalKeyboardKey.f5, LogicalKeyboardKey.f6, LogicalKeyboardKey.f7, LogicalKeyboardKey.f8, //
    LogicalKeyboardKey.f9, LogicalKeyboardKey.f10, LogicalKeyboardKey.f11, LogicalKeyboardKey.f12, //
  ].indexed)
    k: {'f': i + 1},
};

/// What a key of a keyboard connected to the phone means: text, or a protocol
/// key with modifiers. Null for keys that mean nothing on their own, and for
/// those of the phone itself.
({String? text, Object? key, List<String> modifiers})? hardwareKey(KeyEvent e, Set<LogicalKeyboardKey> pressed) {
  if (e is KeyUpEvent) return null;
  bool held(LogicalKeyboardKey a, LogicalKeyboardKey b) => pressed.contains(a) || pressed.contains(b);
  final modifiers = [
    if (held(LogicalKeyboardKey.controlLeft, LogicalKeyboardKey.controlRight)) 'ctrl',
    if (held(LogicalKeyboardKey.altLeft, LogicalKeyboardKey.altLeft)) 'alt',
    if (held(LogicalKeyboardKey.metaLeft, LogicalKeyboardKey.metaRight)) 'meta',
  ];
  final shift = held(LogicalKeyboardKey.shiftLeft, LogicalKeyboardKey.shiftRight);
  if (_named[e.logicalKey] case final key?) {
    return (text: null, key: key, modifiers: [...modifiers, if (shift) 'shift']);
  }
  final label = e.logicalKey.keyLabel;
  if (modifiers.isNotEmpty) {
    if (label.length != 1) return null;
    return (text: null, key: {'char': label.toLowerCase()}, modifiers: [...modifiers, if (shift) 'shift']);
  }
  final c = e.character;
  if (c == null || c.isEmpty || c.codeUnitAt(0) < 32) return null;
  return (text: c, key: null, modifiers: const []);
}
