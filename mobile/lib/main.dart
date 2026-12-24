import 'package:material_ui/material_ui.dart';

import 'screens/home_screen.dart';
import 'services/computers.dart';
import 'services/device_store.dart';
import 'services/discovery.dart';
import 'services/message_hub.dart';
import 'services/notifier.dart';
import 'services/phone_files.dart';
import 'services/prefs.dart';
import 'services/transfers.dart';

Future<void> main() async {
  WidgetsFlutterBinding.ensureInitialized();
  final store = DeviceStore();
  await store.load();
  await Prefs.load();
  await Notifier.init();
  PhoneFiles.init();
  final discovery = LanDiscovery();
  final hub = MessageHub(store, discovery);
  await hub.init();
  final computers = Computers(store, discovery);
  runApp(RemoteWorkApp(
    home: HomeScreen(computers: computers, hub: hub, transfers: Transfers(computers)),
  ));
}

class RemoteWorkApp extends StatelessWidget {
  const RemoteWorkApp({super.key, required this.home});
  final Widget home;

  static const _seed = Color(0xFF4F7CFF);

  ThemeData _theme(Brightness b) => ThemeData(
        colorScheme: ColorScheme.fromSeed(seedColor: _seed, brightness: b),
        useMaterial3: true,
      );

  @override
  Widget build(BuildContext context) {
    return MaterialApp(
      title: 'Remote Work',
      debugShowCheckedModeBanner: false,
      theme: _theme(Brightness.light),
      darkTheme: _theme(Brightness.dark),
      themeMode: ThemeMode.dark,
      home: home,
    );
  }
}
