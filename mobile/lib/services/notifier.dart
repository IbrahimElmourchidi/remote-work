import 'dart:io';

import 'package:flutter_foreground_task/flutter_foreground_task.dart';
import 'package:flutter_local_notifications/flutter_local_notifications.dart';

import '../models/device.dart';
import 'agent_connection.dart';

/// Shows messages from computers in the phone's notification shade.
class Notifier {
  static final _plugin = FlutterLocalNotificationsPlugin();

  /// Called with a device id when a notification is tapped.
  static void Function(String deviceId)? onTap;

  /// Device id of the notification that opened the app's window, if any.
  static Future<String?> launchDeviceId() async {
    final launch = await _plugin.getNotificationAppLaunchDetails();
    return launch?.didNotificationLaunchApp == true ? launch!.notificationResponse?.payload : null;
  }

  static Future<void> init() async {
    await _plugin.initialize(
      settings: const InitializationSettings(
        android: AndroidInitializationSettings('@mipmap/ic_launcher'),
        iOS: DarwinInitializationSettings(
          requestAlertPermission: false,
          requestBadgePermission: false,
          requestSoundPermission: false,
        ),
      ),
      onDidReceiveNotificationResponse: (r) {
        final id = r.payload;
        if (id != null && id.isNotEmpty) onTap?.call(id);
      },
    );
  }

  static Future<void> requestPermission() async {
    if (Platform.isAndroid) {
      await _plugin
          .resolvePlatformSpecificImplementation<AndroidFlutterLocalNotificationsPlugin>()
          ?.requestNotificationsPermission();
    } else if (Platform.isIOS) {
      await _plugin
          .resolvePlatformSpecificImplementation<IOSFlutterLocalNotificationsPlugin>()
          ?.requestPermissions(alert: true, badge: true, sound: true);
    }
  }

  static Future<void> show(SavedDevice device, AgentNotification n) async {
    // Same tag → replaces the previous notification (e.g. a progress update).
    final id = (n.tag != null ? '${device.id}/${n.tag}'.hashCode : n.id) & 0x7fffffff;
    await _plugin.show(
      id: id,
      title: n.title,
      body: n.body.isEmpty ? null : n.body,
      payload: device.id,
      notificationDetails: NotificationDetails(
        android: AndroidNotificationDetails(
          'messages',
          'Messages from computers',
          channelDescription: 'Task updates and other messages sent from your computers',
          importance: Importance.high,
          priority: Priority.high,
          subText: device.name,
          groupKey: 'rw.${device.id}',
          styleInformation: n.body.isEmpty ? null : BigTextStyleInformation(n.body),
          when: n.ts,
          showWhen: true,
        ),
        iOS: DarwinNotificationDetails(subtitle: device.name, threadIdentifier: device.id),
      ),
    );
  }
}

/// Android only: a foreground service (small permanent notification) so the
/// system keeps the app — and its listening connections — alive in the
/// background. iOS doesn't allow this; there messages arrive while the app is open.
class BackgroundKeeper {
  static bool _initialized = false;

  static void _init() {
    if (_initialized) return;
    _initialized = true;
    FlutterForegroundTask.initCommunicationPort();
    FlutterForegroundTask.init(
      androidNotificationOptions: AndroidNotificationOptions(
        channelId: 'listening',
        channelName: 'Listening for messages',
        channelDescription: 'Keeps the connection to your computers open in the background',
        channelImportance: NotificationChannelImportance.LOW,
        priority: NotificationPriority.LOW,
        onlyAlertOnce: true,
      ),
      iosNotificationOptions: const IOSNotificationOptions(showNotification: false),
      foregroundTaskOptions: ForegroundTaskOptions(
        eventAction: ForegroundTaskEventAction.nothing(),
        // The app's own code starts with the process (see App.kt).
        autoRunOnBoot: true,
        autoRunOnMyPackageReplaced: true,
        allowWakeLock: true,
        allowWifiLock: true,
      ),
    );
  }

  static Future<void> show(String text) async {
    if (!Platform.isAndroid) return;
    _init();
    if (await FlutterForegroundTask.isRunningService) {
      await FlutterForegroundTask.updateService(notificationTitle: 'Remote Work', notificationText: text);
    } else {
      await FlutterForegroundTask.startService(
        serviceTypes: [ForegroundServiceTypes.remoteMessaging],
        notificationTitle: 'Remote Work',
        notificationText: text,
      );
    }
  }

  static Future<void> stop() async {
    if (!Platform.isAndroid) return;
    _init();
    if (await FlutterForegroundTask.isRunningService) {
      await FlutterForegroundTask.stopService();
    }
  }

  /// Asks once to be exempt from battery optimization (helps on many phones).
  static Future<void> askBatteryExemption() async {
    if (!Platform.isAndroid) return;
    if (!await FlutterForegroundTask.isIgnoringBatteryOptimizations) {
      await FlutterForegroundTask.requestIgnoreBatteryOptimization();
    }
  }
}
