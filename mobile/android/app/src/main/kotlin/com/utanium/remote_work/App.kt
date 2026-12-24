package com.utanium.remote_work

import android.app.Application
import io.flutter.embedding.engine.FlutterEngine
import io.flutter.embedding.engine.dart.DartExecutor

/**
 * Runs the Dart side for as long as the process lives, not only while the
 * window is open. Messages from the computer must keep arriving after the app
 * is swiped away, after a restart of the phone and after an update; in all of
 * these the foreground service starts this process without a window.
 */
class App : Application() {
    lateinit var engine: FlutterEngine
        private set
    lateinit var files: PhoneFiles
        private set

    override fun onCreate() {
        super.onCreate()
        engine = FlutterEngine(this)
        files = PhoneFiles(this, engine.dartExecutor.binaryMessenger)
        engine.dartExecutor.executeDartEntrypoint(DartExecutor.DartEntrypoint.createDefault())
    }
}
