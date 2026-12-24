// The whole app on a phone, or a simulated one, with a real computer:
//   flutter test integration_test -d <device> \
//     --dart-define=AGENT_PIN=123456 --dart-define=AGENT_HOST=192.168.1.20
// The agent needs that PIN as its fixed one, and RW in its environment: the
// path of the `rw` command. Uses the app's real storage: not for a phone in use.
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:integration_test/integration_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:remote_work/main.dart' as app;
import 'package:remote_work/services/device_store.dart';
import 'package:xterm2/xterm.dart';

const host = String.fromEnvironment('AGENT_HOST', defaultValue: '127.0.0.1');
const port = int.fromEnvironment('AGENT_PORT', defaultValue: 47800);
const pin = String.fromEnvironment('AGENT_PIN');

void main() {
  IntegrationTestWidgetsFlutterBinding.ensureInitialized();

  testWidgets('pair, screen, terminal, files, status and a question', (tester) async {
    String onScreen() => [
          for (final e in find.byType(Text).evaluate()) (e.widget as Text).data ?? '',
        ].where((t) => t.isNotEmpty).join(' | ');

    String? toast;
    Future<void> until(String what, bool Function() ready, {int seconds = 30}) async {
      final started = DateTime.now();
      void listen() {
        final said = find.descendant(of: find.byType(SnackBar), matching: find.byType(Text)).evaluate();
        if (said.isNotEmpty) {
          final text = (said.first.widget as Text).data;
          if (text != toast) debugPrint('The app says: $text');
          toast = text;
        }
      }

      while (!ready()) {
        if (DateTime.now().difference(started).inSeconds > seconds) fail('No $what. On the screen: ${onScreen()}');
        await tester.pump(const Duration(milliseconds: 100));
        listen();
      }
      debugPrint('OK ${DateTime.now().difference(started).inMilliseconds} ms: $what');
      // Pages slide in, and a tap would miss them. A slow simulator also stops for
      // seconds when it shows the camera or keyboard for the first time.
      final done = DateTime.now();
      for (var smooth = 0; smooth < 8 && DateTime.now().difference(done).inSeconds < 30;) {
        final before = DateTime.now();
        await tester.pump(const Duration(milliseconds: 100));
        smooth = DateTime.now().difference(before).inMilliseconds < 500 ? smooth + 1 : 0;
      }
    }

    Future<void> tap(Finder f) async {
      // Messages cover the buttons at the bottom for a moment.
      final free = f.hitTestable();
      await until(f.describeMatch(Plurality.zero), () => free.evaluate().isNotEmpty);
      await until('nothing in front of it', () => free.evaluate().isNotEmpty);
      await tester.tap(free.first);
      await tester.pump();
    }

    String terminal() => [
          for (final e in find.byType(TerminalView).evaluate()) (e.widget as TerminalView).terminal.buffer.getText(),
        ].join();
    Future<void> run(String command) async {
      await tap(find.byTooltip('Write or dictate'));
      await until('text field', () => find.text('Send').evaluate().isNotEmpty);
      await tester.enterText(find.byType(TextField).last, command);
      await tap(find.text('Send'));
      await until('terminal again', () => find.text('Only insert').evaluate().isEmpty);
    }

    app.main();
    await until('home screen', () => find.text('Add computer').evaluate().isNotEmpty);

    // The computer announces itself on the network. Then the PIN is enough.
    var found = false;
    for (var i = 0; i < 100 && !found; i++) {
      await tester.pump(const Duration(milliseconds: 100));
      found = find.text('Nearby — tap to pair').evaluate().isNotEmpty;
    }
    debugPrint(found ? 'OK found on the network' : 'NOT found on the network');

    for (var i = 1; find.byTooltip('Disconnect').evaluate().isEmpty; i++) {
      expect(i, lessThan(4), reason: 'could not connect: $toast');
      await until('no old message', () => find.byType(SnackBar).evaluate().isEmpty);
      toast = null;
      await tap(find.text('Add computer'));
      await tap(find.text('Enter PIN instead'));
      await until('address form', () => find.byType(TextField).evaluate().length == 3);
      await tester.enterText(find.byType(TextField).at(0), host);
      await tester.enterText(find.byType(TextField).at(1), '$port');
      await tester.enterText(find.byType(TextField).at(2), pin);
      await tester.pump();
      await tap(find.text('Connect'));
      await until('remote screen, or the reason why not',
          () => find.byTooltip('Disconnect').evaluate().isNotEmpty || (toast?.startsWith('Could not') ?? false), seconds: 90);
    }
    await until('picture of the computer', () => find.byType(CircularProgressIndicator).evaluate().isEmpty);
    for (var i = 0; i < 20; i++) {
      await tester.pump(const Duration(milliseconds: 100));
    }
    await tap(find.byTooltip('Disconnect'));

    await tap(find.text('Terminal'));
    await until('terminal', () => terminal().trim().isNotEmpty);
    await run(r'echo sum-$((40+2))');
    await until('output', () => terminal().contains('sum-42'));
    await run('echo "from the computer" > rw-test-file.txt');
    // Asks this phone, which answers on the home screen.
    await run(r'a=$("$RW" ask "Which one?" -o First -o Second); echo "answer: ${a}."');
    await tester.pageBack();

    await tap(find.text('Second'));
    await until('answer taken', () => find.text('First').evaluate().isEmpty);
    await tap(find.text('Terminal'));
    await until('answer on the computer', () => terminal().contains('answer: Second.'));
    await tester.pageBack();

    await tap(find.text('Files'));
    await tap(find.byTooltip('Search'));
    await tester.enterText(find.byType(TextField).last, 'rw-test-file');
    await tap(find.text('rw-test-file.txt'));
    await until('text of the file', () => find.textContaining('from the computer', findRichText: true).evaluate().isNotEmpty);
    await tester.pageBack();
    await until('files', () => find.byTooltip('Close').evaluate().isNotEmpty);
    await tap(find.byTooltip('Close'));

    await tap(find.text('Power'));
    await until('status', () => find.textContaining('On for').evaluate().isNotEmpty);

    // Kept where the next start finds it.
    final store = DeviceStore();
    await store.load();
    expect(store.devices.single.token, isNotEmpty);
    expect(store.devices.single.features, containsAll(['terminal', 'files']));
    await SystemChannels.textInput.invokeMethod<void>('TextInput.hide');
  }, skip: pin.isEmpty, timeout: const Timeout(Duration(minutes: 12)));
}
