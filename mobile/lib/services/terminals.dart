import 'dart:async';
import 'dart:convert';
import 'dart:math' as math;

import 'package:flutter/foundation.dart';
import 'package:xterm2/xterm.dart';

import '../models/computer.dart';
import 'agent_connection.dart';

/// What to send for [typed] while Ctrl or Alt are held on the bar above the
/// keyboard; null when they don't apply to it.
String? withModifiers(String typed, Iterable<String> modifiers) {
  if (typed.length != 1) return null;
  var code = typed.codeUnitAt(0);
  if (modifiers.contains('ctrl')) {
    final upper = typed.toUpperCase().codeUnitAt(0);
    code = switch (upper) {
      0x20 => 0,
      >= 0x40 && <= 0x5f => upper & 0x1f,
      _ => code,
    };
  }
  return '${modifiers.contains('alt') ? '\x1b' : ''}${String.fromCharCode(code)}';
}

/// A terminal on the computer, as it is shown here.
class TerminalTab {
  TerminalTab._(this._owner, this.id, String title) : title = ValueNotifier(title) {
    terminal = Terminal(
      maxLines: 5000,
      windowsPtyMode: _owner.windows,
      onOutput: (text) {
        if (!_past) _owner._typed(this, text);
      },
      onResize: (cols, rows, _, _) {
        if (!_fitting) _owner._resized(this, cols, rows);
      },
      onTitleChange: (t) {
        if (t.trim().isNotEmpty) this.title.value = t.trim();
      },
      onBell: () {
        if (!_past) _owner.onBell?.call();
      },
    );
    _decoder = _newDecoder();
    _fit();
  }

  final Terminals _owner;
  final int id;
  final ValueNotifier<String> title;
  late final Terminal terminal;
  final controller = TerminalController();

  /// The computer sends what it prints on the present connection.
  bool _attached = false;

  /// What comes next was printed earlier.
  bool _pastFollows = false;

  /// While writing that: programs asked the terminal things then, and must not
  /// get an answer now.
  bool _past = false;

  bool _fitting = false;

  /// As large as the screen before anything is written, which may be sooner than
  /// it is shown. Programs move the cursor by lines: in another width they would
  /// write over text that should stay.
  void _fit() {
    _fitting = true;
    terminal.resize(_owner.size.$1, _owner.size.$2);
    _fitting = false;
  }

  /// Characters may be split between two messages.
  late ByteConversionSink _decoder;

  ByteConversionSink _newDecoder() =>
      const Utf8Decoder(allowMalformed: true).startChunkedConversion(_WriteTo(terminal));

  void _print(Uint8List data) {
    if (_pastFollows) {
      _pastFollows = false;
      _decoder = _newDecoder();
      _past = true;
    }
    try {
      _decoder.add(data);
    } finally {
      _past = false;
    }
  }
}

class _WriteTo implements Sink<String> {
  _WriteTo(this.terminal);
  final Terminal terminal;

  @override
  void add(String data) => terminal.write(data);

  @override
  void close() {}
}

/// The terminals of one computer. They run there, so losing the connection
/// ends nothing: it is opened again as long as somebody looks at them.
class Terminals extends ChangeNotifier {
  Terminals(this._connect, {this.windows = false}) {
    _run();
  }

  final Future<AgentConnection> Function() _connect;

  /// The computer runs Windows.
  final bool windows;

  /// Ctrl, Alt… held on the bar above the keyboard, or nothing. Asking turns them off.
  List<String> Function()? takeModifiers;
  VoidCallback? onBell;

  /// The last terminal ended.
  VoidCallback? onEmpty;

  /// Something did not work, in words for the user.
  void Function(String message)? onError;

  final _tabs = <TerminalTab>[];
  List<TerminalTab> get tabs => List.unmodifiable(_tabs);

  TerminalTab? _current;
  TerminalTab? get current => _current;

  AgentConnection? _conn;
  AgentConnection? get connection => _conn;
  bool get connected => _conn != null;

  /// Why there is no connection.
  String? get problem => _problem;
  String? _problem;

  /// Pairing is gone: trying again is pointless.
  bool get givenUp => _givenUp;
  bool _givenUp = false;

  /// Columns and rows that fit on the screen.
  (int, int) size = (80, 24);

  bool _disposed = false, _asleep = false, _connecting = false;
  bool _listed = false;
  Timer? _resizeTimer, _retry;
  final _subs = <StreamSubscription<void>>[];

  static const _delays = [0, 1, 2, 4, 8, 15];

  Future<void> _run([int attempt = 0]) async {
    if (_disposed || _asleep || _connecting || _conn != null) return;
    _retry?.cancel();
    _connecting = true;
    AgentConnection? conn;
    try {
      conn = await _connect();
      _problem = null;
    } on AgentAuthException catch (e) {
      _problem = '$e';
      _givenUp = true;
    } catch (e) {
      _problem = '$e';
    }
    _connecting = false;
    if (_disposed || _asleep) {
      conn?.close();
      return;
    }
    if (conn != null) {
      _use(conn);
    } else if (!_givenUp) {
      _retry = Timer(Duration(seconds: _delays[math.min(attempt + 1, _delays.length - 1)]), () => _run(attempt + 1));
    }
    notifyListeners();
  }

  void _use(AgentConnection c) {
    _conn = c;
    _listed = false;
    void onList() => _onList(c.terminals.value ?? const []);
    c.terminals.addListener(onList);
    _subs.addAll([
      c.terminalOpened.listen(_onOpened),
      c.terminalOutput.listen((o) => (byId(o.$1) ?? _add(o.$1, '')).._print(o.$2)),
      c.terminalClosed.listen(_onClosed),
      c.errors.listen((e) => onError?.call(e)),
    ]);
    c.closed.then((_) {
      if (_conn != c) return;
      _drop();
      _run();
      if (!_disposed) notifyListeners();
    });
    c.listTerminals();
  }

  void _drop() {
    for (final s in _subs) {
      s.cancel();
    }
    _subs.clear();
    _conn = null;
    for (final t in _tabs) {
      t._attached = false;
    }
  }

  TerminalTab? byId(int id) {
    for (final t in _tabs) {
      if (t.id == id) return t;
    }
    return null;
  }

  TerminalTab _add(int id, String title) {
    final t = TerminalTab._(this, id, title);
    _tabs.add(t);
    return t;
  }

  void _onList(List<TerminalInfo> all) {
    final ids = {for (final t in all) t.id};
    _tabs.removeWhere((t) => !ids.contains(t.id));
    for (final info in all) {
      if (byId(info.id) == null) _add(info.id, info.title);
    }
    if (!_listed) {
      _listed = true;
      final was = _current;
      if (was != null && _tabs.contains(was)) {
        select(was);
      } else if (all.isEmpty) {
        _current = null;
        if (was == null) {
          open();
        } else {
          onError?.call('The terminals ended while the phone was away.');
          onEmpty?.call();
        }
      } else {
        // The one where something happened last.
        select(byId(all.reduce((a, b) => a.quiet <= b.quiet ? a : b).id)!);
      }
    } else if (_current != null && !_tabs.contains(_current)) {
      _next(0);
    }
    notifyListeners();
  }

  void _onOpened(TerminalInfo info) {
    final t = byId(info.id) ?? _add(info.id, info.title);
    if (info.title.isNotEmpty) t.title.value = info.title;
    if (!t._attached) {
      // A new one, opened by this phone.
      t._attached = true;
      _current = t;
    }
    notifyListeners();
  }

  void _onClosed(int id) {
    final i = _tabs.indexWhere((t) => t.id == id);
    if (i < 0) return;
    final ended = _tabs.removeAt(i);
    if (ended == _current) _next(i);
    notifyListeners();
  }

  void _next(int i) {
    _current = null;
    if (_tabs.isEmpty) {
      onEmpty?.call();
    } else {
      select(_tabs[math.min(i, _tabs.length - 1)]);
    }
  }

  /// Starts a new one.
  void open() => _conn?.openTerminal(cols: size.$1, rows: size.$2);

  void select(TerminalTab t) {
    _current = t.._fit();
    if (!t._attached && _conn != null) {
      t
        .._attached = true
        .._pastFollows = true;
      _conn!.openTerminal(id: t.id, cols: size.$1, rows: size.$2);
    } else {
      _conn?.resizeTerminal(t.id, size.$1, size.$2);
    }
    notifyListeners();
  }

  /// Ends what runs in it.
  void close(TerminalTab t) => _conn?.closeTerminal(t.id);

  /// Which ones run may have changed on the computer.
  void refresh() => _conn?.listTerminals();

  void _typed(TerminalTab t, String text) {
    var out = text;
    if (text.length == 1) {
      final held = takeModifiers?.call() ?? const [];
      if (held.isNotEmpty) out = withModifiers(text, held) ?? text;
    }
    _conn?.writeTerminal(t.id, utf8.encode(out));
  }

  /// A keyboard that slides in changes the size many times.
  void _resized(TerminalTab t, int cols, int rows) {
    size = (cols, rows);
    _resizeTimer?.cancel();
    _resizeTimer = Timer(const Duration(milliseconds: 120), () {
      if (_current case final now? when now._attached) _conn?.resizeTerminal(now.id, size.$1, size.$2);
    });
  }

  /// Nobody looks: no data is used.
  void sleep() {
    _asleep = true;
    _retry?.cancel();
    final c = _conn;
    _drop();
    c?.close();
  }

  void wakeUp() {
    if (!_asleep && _retry?.isActive != true) return;
    _asleep = false;
    _run();
    notifyListeners();
  }

  @override
  void dispose() {
    _disposed = true;
    _retry?.cancel();
    _resizeTimer?.cancel();
    final c = _conn;
    _drop();
    c?.close();
    super.dispose();
  }
}
