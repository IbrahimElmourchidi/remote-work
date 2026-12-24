import 'package:material_ui/material_ui.dart';

import '../models/device.dart';
import '../services/agent_connection.dart';

/// Choose what to see: one program's window, a screen, or all screens.
class ViewSheet extends StatefulWidget {
  const ViewSheet({super.key, required this.conn, required this.beforeChange});
  final AgentConnection conn;
  final VoidCallback beforeChange;

  @override
  State<ViewSheet> createState() => _ViewSheetState();
}

class _ViewSheetState extends State<ViewSheet> {
  AgentConnection get conn => widget.conn;

  @override
  void initState() {
    super.initState();
    conn.windows.value = null; // the last list may be out of date
    conn.listWindows();
  }

  void _pick(VoidCallback select) {
    widget.beforeChange();
    select();
    Navigator.of(context).pop();
  }

  @override
  Widget build(BuildContext context) {
    final text = Theme.of(context).textTheme;
    return DraggableScrollableSheet(
      expand: false,
      initialChildSize: 0.6,
      maxChildSize: 0.9,
      builder: (context, scroll) => ListenableBuilder(
        listenable: Listenable.merge([conn.monitors, conn.activeMonitor, conn.windows, conn.activeWindow]),
        builder: (context, _) {
          final screens = conn.monitors.value;
          final windows = conn.windows.value;
          final window = conn.activeWindow.value;
          final screen = window == null ? conn.activeMonitor.value : null;

          Widget header(String title) => Padding(
                padding: const EdgeInsets.fromLTRB(20, 12, 20, 4),
                child: Text(title, style: text.titleMedium),
              );
          Widget option(bool selected, IconData icon, String title, String subtitle, VoidCallback select) => ListTile(
                contentPadding: const EdgeInsets.symmetric(horizontal: 20),
                leading: Icon(icon),
                title: Text(title, maxLines: 1, overflow: TextOverflow.ellipsis),
                subtitle: Text(subtitle, maxLines: 1, overflow: TextOverflow.ellipsis),
                trailing: selected ? const Icon(Icons.check) : null,
                selected: selected,
                onTap: () => _pick(select),
              );

          return ListView(controller: scroll, children: [
            header('One program'),
            if (windows == null)
              const Padding(padding: EdgeInsets.all(20), child: Center(child: CircularProgressIndicator()))
            else if (windows.isEmpty)
              const ListTile(title: Text('No open windows'))
            else
              for (final w in windows)
                option(w.id == window?.id, Icons.web_asset, w.title.isEmpty ? w.app : w.title, _about(w),
                    () => conn.selectWindow(w)),
            header(screens.length > 1 ? 'Whole screen' : 'Everything'),
            for (final m in screens)
              option(
                screen == m.index,
                Icons.desktop_windows_outlined,
                screens.length > 1 ? 'Screen ${m.index + 1}${m.primary ? ' (main)' : ''}' : 'The whole screen',
                '${m.name} · ${m.width}×${m.height}',
                () => conn.selectMonitor(m.index),
              ),
            if (screens.length > 1)
              option(
                screen == AgentConnection.allMonitors,
                Icons.view_column_outlined,
                'All screens side by side',
                'Uses the most data',
                () => conn.selectMonitor(AgentConnection.allMonitors),
              ),
            const SizedBox(height: 16),
          ]);
        },
      ),
    );
  }

  static String _about(WindowInfo w) => [
        if (w.app.isNotEmpty && w.title.isNotEmpty) w.app,
        w.minimized ? 'minimized' : '${w.width}×${w.height}',
      ].join(' · ');
}
