import 'package:material_ui/material_ui.dart';

import 'screens/home_screen.dart';
import 'services/device_store.dart';
import 'services/discovery.dart';
import 'services/message_hub.dart';
import 'services/notifier.dart';

Future<void> main() async {
  WidgetsFlutterBinding.ensureInitialized();
  final store = DeviceStore();
  await store.load();
  await Notifier.init();
  final discovery = LanDiscovery();
  final hub = MessageHub(store, discovery);
  await hub.init();
  runApp(RemoteWorkApp(store: store, discovery: discovery, hub: hub));
}

class RemoteWorkApp extends StatelessWidget {
  const RemoteWorkApp({super.key, required this.store, required this.discovery, required this.hub});
  final DeviceStore store;
  final LanDiscovery discovery;
  final MessageHub hub;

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
      home: HomeScreen(store: store, discovery: discovery, hub: hub),
    );
  }
}
