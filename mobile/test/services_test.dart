import 'dart:convert';

import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:remote_work/models/computer.dart';
import 'package:remote_work/screens/files_screen.dart';
import 'package:remote_work/screens/file_view_screen.dart';
import 'package:remote_work/screens/terminal_screen.dart';
import 'package:remote_work/services/computers.dart';
import 'package:remote_work/services/hardware_keys.dart';
import 'package:remote_work/services/message_hub.dart';
import 'package:remote_work/services/terminals.dart';
import 'package:remote_work/widgets/computer_sheet.dart';

void main() {
  group('the first way that works', () {
    const patience = Duration(milliseconds: 40);
    Future<String> after(int ms, String value) => Future.delayed(Duration(milliseconds: ms), () => value);
    Future<String> failAfter(int ms, String error) =>
        Future.delayed(Duration(milliseconds: ms), () => throw StateError(error));

    test('a slow start does not hold up the next one, and the loser is closed', () async {
      final discarded = <String>[];
      final won = await firstToWork([() => after(200, 'slow'), () => after(10, 'quick')],
          patience: patience, discard: discarded.add);
      expect(won, 'quick');
      await Future<void>.delayed(const Duration(milliseconds: 250));
      expect(discarded, ['slow']);
    });

    test('the second is not even tried when the first is quick', () async {
      var tried = false;
      final won = await firstToWork([() => after(5, 'home'), () { tried = true; return after(5, 'internet'); }],
          patience: patience, discard: (_) {});
      await Future<void>.delayed(patience * 2);
      expect((won, tried), ('home', false));
    });

    test('a failure starts the next at once; the last error counts', () async {
      final clock = Stopwatch()..start();
      await expectLater(
        firstToWork<String>([() => failAfter(1, 'a'), () => failAfter(1, 'b')],
            patience: const Duration(seconds: 5), discard: (_) {}),
        throwsA(isA<StateError>().having((e) => e.message, 'message', 'b')),
      );
      expect(clock.elapsedMilliseconds, lessThan(1000));
    });

    test('being refused ends it', () async {
      await expectLater(
        firstToWork<String>([() => failAfter(1, 'refused'), () => after(1, 'x')],
            patience: patience, discard: (_) {}, fatal: (_) => true),
        throwsStateError,
      );
    });
  });

  test('the packet that wakes a computer', () {
    final p = Computers.wakePacket('aa:BB:0c:dd:ee:01')!;
    expect(p.length, 102);
    expect(p.take(6), everyElement(255));
    expect(p.sublist(96), [0xaa, 0xbb, 0x0c, 0xdd, 0xee, 1]);
    expect(Computers.wakePacket('aa:bb'), isNull);
    expect(Computers.wakePacket('aa:bb:cc:dd:ee:zz'), isNull);
  });

  test('Ctrl and Alt of the bar change what the phone keyboard types', () {
    expect(withModifiers('c', ['ctrl']), '\x03');
    expect(withModifiers('C', ['ctrl']), '\x03');
    expect(withModifiers('[', ['ctrl']), '\x1b');
    expect(withModifiers(' ', ['ctrl']), '\x00');
    expect(withModifiers('b', ['alt']), '\x1bb');
    expect(withModifiers('\r', ['alt']), '\x1b\r', reason: 'a new line in many programs');
    expect(withModifiers('1', ['ctrl']), '1');
    expect(withModifiers('\x1b[A', ['ctrl']), isNull);
  });

  test('paths are one word for a shell', () {
    expect(quotePath('/home/me/a-b_1.png', windows: false), '/home/me/a-b_1.png');
    expect(quotePath("/tmp/it's here.png", windows: false), r"'/tmp/it'\''s here.png'");
    expect(quotePath(r'C:\Users\me\a.png', windows: true), r'C:\Users\me\a.png');
    expect(quotePath(r'C:\My files\a.png', windows: true), r'"C:\My files\a.png"');
  });

  test('every folder on the way', () {
    expect(foldersTo('/home/me'), [('/', '/'), ('home', '/home'), ('me', '/home/me')]);
    expect(foldersTo('/'), [('/', '/')]);
    expect(foldersTo(r'C:\Users\me'), [('C:', r'C:\'), ('Users', r'C:\Users'), ('me', r'C:\Users\me')]);
    expect(foldersTo('C:\\'), [('C:', r'C:\')]);
    expect(nameOfPath('/home/me/'), 'me');
    expect(nameOfPath('/'), '/');
  });

  test('folders from Linux and Windows', () {
    Map<String, dynamic> j(String path) => {
          'path': path,
          'parent': null,
          'places': [['Home', '/home/me']],
          'entries': [{'name': 'a.txt', 'dir': false, 'size': 3, 'modified': 5}],
        };
    expect(RemoteFolder.fromJson(j('/')).entries.single.path, '/a.txt');
    expect(RemoteFolder.fromJson(j('/tmp')).entries.single.path, '/tmp/a.txt');
    expect(RemoteFolder.fromJson(j('C:\\')).entries.single.path, r'C:\a.txt');
    expect(RemoteFolder.fromJson(j(r'C:\x')).entries.single.path, r'C:\x\a.txt');
    expect(RemoteFolder.fromJson(j('/')).places, [('Home', '/home/me')]);
  });

  test('what can be looked at without downloading', () {
    RemoteFile f(String name, [int size = 1000]) => RemoteFile(path: '/$name', name: name, size: size);
    expect([f('a.PNG'), f('main.rs'), f('Makefile'), f('x.log')].map(canShow), everyElement(isTrue));
    expect([f('a.zip'), f('movie.mp4'), f('big.log', 5 << 20), f('noext')].map(canShow), everyElement(isFalse));
  });

  test('dates and times', () {
    final now = DateTime(2026, 12, 24, 15);
    expect(shortDate(DateTime(2026, 12, 24, 9, 5), now: now), '09:05');
    expect(shortDate(DateTime(2026, 3, 2, 9, 5), now: now), '2 Mar 09:05');
    expect(shortDate(DateTime(2025, 12, 24, 9, 5), now: now), '24 Dec 2025');
    expect(formatUptime(const Duration(minutes: 8)), '8 min');
    expect(formatUptime(const Duration(hours: 5, minutes: 62)), '6 h 2 min');
    expect(formatUptime(const Duration(days: 3, hours: 1)), '3 days');
  });

  test('messages survive a restart of the app, with what was answered', () {
    final m = HubMessage(
      deviceId: 'd', deviceName: 'pc', id: 4, title: 'Deploy?', body: '', ts: 1, tag: 'x',
      ask: const Ask(options: ['Yes', 'No'], text: true),
      file: const RemoteFile(path: '/a b', name: 'a b', size: 7),
    );
    HubMessage again(HubMessage m) =>
        HubMessage.fromJson(jsonDecode(jsonEncode(m.toJson())) as Map<String, dynamic>);
    expect(again(m).open, isTrue);
    expect(again(m).ask!.options, ['Yes', 'No']);
    expect(again(m).ask!.freeText, isTrue);
    expect((again(m).file!.path, again(m).file!.size), ('/a b', 7));
    m.ask = m.ask!.close('No');
    expect((again(m).open, again(m).ask!.answer), (false, 'No'));
    // Stored by the version before.
    expect(HubMessage.fromJson({'d': 'd', 'id': 1, 't': 'x'}).open, isFalse);
  });

  group('a keyboard connected to the phone', () {
    KeyDownEvent down(LogicalKeyboardKey key, [String? character]) => KeyDownEvent(
        physicalKey: PhysicalKeyboardKey.keyA, logicalKey: key, character: character, timeStamp: Duration.zero);

    test('types text and presses keys with modifiers', () {
      expect(hardwareKey(down(LogicalKeyboardKey.keyA, 'A'), {})!.text, 'A');
      final copy = hardwareKey(down(LogicalKeyboardKey.keyC, 'c'), {LogicalKeyboardKey.controlLeft})!;
      expect(copy.text, isNull);
      expect(copy.key, {'char': 'c'});
      expect(copy.modifiers, ['ctrl']);
      final select = hardwareKey(down(LogicalKeyboardKey.arrowLeft), {LogicalKeyboardKey.shiftLeft})!;
      expect(select.key, 'left');
      expect(select.modifiers, ['shift']);
      expect(hardwareKey(down(LogicalKeyboardKey.f5), {})!.key, {'f': 5});
    });

    test('keeps characters typed with AltGr, and leaves the phone its keys', () {
      expect(hardwareKey(down(LogicalKeyboardKey.keyQ, '@'), {LogicalKeyboardKey.altRight})!.text, '@');
      expect(hardwareKey(down(LogicalKeyboardKey.shiftLeft), {LogicalKeyboardKey.shiftLeft}), isNull);
      expect(hardwareKey(down(LogicalKeyboardKey.goBack), {}), isNull);
    });
  });

}
