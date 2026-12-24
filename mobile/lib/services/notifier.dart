import 'dart:convert';
import 'dart:io';
import 'dart:isolate';
import 'dart:ui';

import 'package:flutter/foundation.dart';
import 'package:flutter_foreground_task/flutter_foreground_task.dart';
import 'package:flutter_local_notifications/flutter_local_notifications.dart';

import 'message_hub.dart';

/// What was done with a notification.
typedef Tapped = ({String deviceId, int? message, String? action});

const _answersPort = 'remote_work_answers';

/// Buttons are handled in an isolate of their own; the connections live in the
/// main one, which may be just starting up.
@pragma('vm:entry-point')
Future<void> _onBackgroundAction(NotificationResponse r) async {
  for (var i = 0; i < 100; i++) {
    final port = IsolateNameServer.lookupPortByName(_answersPort);
    if (port != null) {
      port.send([r.payload, r.actionId, r.input]);
      return;
    }
    await Future<void>.delayed(const Duration(milliseconds: 200));
  }
}

/// Shows messages from computers in the phone's notification shade.
class Notifier {
  static final _plugin = FlutterLocalNotificationsPlugin();

  /// Called when a notification, or a button that opens the app, is tapped.
  static void Function(Tapped tapped)? onTap;

  /// Called when a question is answered in the notification.
  static void Function(String deviceId, int message, String text)? onAnswer;

  /// The notification that opened the app's window, if any.
  static Future<Tapped?> launchedBy() async {
    final launch = await _plugin.getNotificationAppLaunchDetails();
    return launch?.didNotificationLaunchApp == true ? _tapped(launch!.notificationResponse) : null;
  }

  static Tapped? _tapped(NotificationResponse? r) {
    try {
      final p = jsonDecode(r?.payload ?? '') as Map<String, dynamic>;
      return (deviceId: p['d'] as String, message: p['id'] as int?, action: r!.actionId);
    } catch (_) {
      return null;
    }
  }

  static Future<void> init() async {
    final answers = ReceivePort();
    IsolateNameServer.removePortNameMapping(_answersPort);
    IsolateNameServer.registerPortWithName(answers.sendPort, _answersPort);
    answers.listen((m) {
      final [payload as String?, action as String?, input as String?] = m as List;
      final p = jsonDecode(payload ?? '{}') as Map<String, dynamic>;
      final options = (p['options'] as List? ?? const []).cast<String>();
      final i = int.tryParse(action ?? '');
      final text = input ?? (i != null && i < options.length ? options[i] : null);
      if (text != null) onAnswer?.call(p['d'] as String, p['id'] as int, text);
    });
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
        if (_tapped(r) case final t?) onTap?.call(t);
      },
      onDidReceiveBackgroundNotificationResponse: _onBackgroundAction,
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

  /// Same tag → replaces the previous notification (e.g. a progress update).
  static int _id(HubMessage m) => (m.tag != null ? '${m.deviceId}/${m.tag}'.hashCode : m.id) & 0x7fffffff;

  static Future<void> cancel(HubMessage m) => _plugin.cancel(id: _id(m));

  /// Android shows three buttons at most.
  static List<AndroidNotificationAction> _buttons(HubMessage m) {
    final ask = m.ask;
    if (ask == null) {
      return [if (m.file != null) const AndroidNotificationAction('download', 'Download', showsUserInterface: true)];
    }
    final all = ask.options.length;
    final fits = all <= (ask.freeText ? 2 : 3);
    return [
      for (final (i, o) in ask.options.take(fits ? all : 2).indexed) AndroidNotificationAction('$i', o),
      if (!fits)
        const AndroidNotificationAction('more', 'More…', showsUserInterface: true, cancelNotification: false)
      else if (ask.freeText)
        const AndroidNotificationAction(
          'reply',
          'Answer',
          inputs: [AndroidNotificationActionInput(label: 'Your answer')],
          allowGeneratedReplies: true,
        ),
    ];
  }

  /// What the notification says under the title. It has room for about ten
  /// lines, and nobody should allow something without knowing that there is more.
  @visibleForTesting
  static String textOf(HubMessage m) {
    final lines = m.body.split('\n').fold(0, (n, line) => n + 1 + line.length ~/ 45);
    return m.ask != null && lines > 9 ? '⚠ Long. Tap to read all of it before you answer.\n${m.body}' : m.body;
  }

  static Future<void> show(HubMessage m) async {
    final picture = m.image == null ? null : FilePathAndroidBitmap(m.image!);
    final question = m.ask != null;
    final text = textOf(m);
    await _plugin.show(
      id: _id(m),
      title: m.title,
      body: text.isEmpty ? null : text,
      payload: jsonEncode({'d': m.deviceId, 'id': m.id, 'options': ?m.ask?.options}),
      notificationDetails: NotificationDetails(
        android: AndroidNotificationDetails(
          question ? 'questions' : 'messages',
          question ? 'Questions from computers' : 'Messages from computers',
          channelDescription: question
              ? 'Programs on your computers that wait for your answer'
              : 'Task updates and other messages sent from your computers',
          importance: Importance.high,
          priority: Priority.high,
          subText: m.deviceName,
          groupKey: 'rw.${m.deviceId}',
          largeIcon: picture,
          styleInformation: picture != null
              ? BigPictureStyleInformation(picture, hideExpandedLargeIcon: true, summaryText: text.isEmpty ? null : text)
              : text.isEmpty
                  ? null
                  : BigTextStyleInformation(text),
          when: m.ts,
          showWhen: true,
          actions: _buttons(m),
        ),
        iOS: DarwinNotificationDetails(subtitle: m.deviceName, threadIdentifier: m.deviceId),
      ),
    );
  }

  static Future<void> tooLate(HubMessage m) => _plugin.show(
        id: _id(m),
        title: 'Your answer came too late',
        body: '${m.deviceName} no longer waits for it: ${m.title}',
        payload: jsonEncode({'d': m.deviceId, 'id': m.id}),
        notificationDetails: const NotificationDetails(
          android: AndroidNotificationDetails('messages', 'Messages from computers'),
          iOS: DarwinNotificationDetails(),
        ),
      );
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

  /// What the notification should say; `null` = not wanted.
  static String? _wanted;
  static bool _busy = false;

  static Future<void> show(String text) => _change(text);
  static Future<void> stop() => _change(null);

  /// One change at a time: starting takes a moment, and what is asked for
  /// meanwhile would get lost.
  static Future<void> _change(String? text) async {
    _wanted = text;
    if (!Platform.isAndroid || _busy) return;
    _busy = true;
    try {
      _init();
      String? done;
      do {
        done = _wanted;
        await _apply(done);
      } while (done != _wanted);
    } finally {
      _busy = false;
    }
  }

  static Future<void> _apply(String? text) async {
    final running = await FlutterForegroundTask.isRunningService;
    if (text == null) {
      if (running) await FlutterForegroundTask.stopService();
    } else if (running) {
      await FlutterForegroundTask.updateService(notificationTitle: 'Remote Work', notificationText: text);
    } else {
      await FlutterForegroundTask.startService(
        serviceTypes: [ForegroundServiceTypes.remoteMessaging],
        notificationTitle: 'Remote Work',
        notificationText: text,
      );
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
