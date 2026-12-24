package com.utanium.remote_work

import android.app.Activity
import android.content.ActivityNotFoundException
import android.content.ContentValues
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.os.Environment
import android.os.Handler
import android.os.Looper
import android.provider.MediaStore
import android.provider.OpenableColumns
import android.webkit.MimeTypeMap
import androidx.core.content.FileProvider
import androidx.core.content.IntentCompat
import io.flutter.plugin.common.BinaryMessenger
import io.flutter.plugin.common.MethodCall
import io.flutter.plugin.common.MethodChannel
import java.io.File
import java.util.UUID
import java.util.concurrent.Executors

/**
 * Files on the phone for the Dart side: choose some, save a download, open it,
 * and receive what other apps share. Belongs to the process, like the engine;
 * [activity] is there only while the window is.
 */
class PhoneFiles(private val context: Context, messenger: BinaryMessenger) {
    var activity: Activity? = null
    private val channel = MethodChannel(messenger, "remote_work/files")
    private val worker = Executors.newSingleThreadExecutor()
    private val main = Handler(Looper.getMainLooper())
    private var picking: MethodChannel.Result? = null
    private var shared: Map<String, Any?>? = null

    init {
        channel.setMethodCallHandler(::handle)
    }

    private fun handle(call: MethodCall, result: MethodChannel.Result) {
        when (call.method) {
            "takeShared" -> {
                result.success(shared)
                shared = null
            }
            "cacheDir" -> result.success(context.cacheDir.path)
            "pick" -> pick(result)
            "saveToDownloads" -> inBackground(result) {
                save(File(call.argument<String>("path")!!), call.argument<String>("name")!!)
            }
            "open" -> result.success(open(Uri.parse(call.argument<String>("uri"))))
            else -> result.notImplemented()
        }
    }

    private fun inBackground(result: MethodChannel.Result, work: () -> Any?) = worker.execute {
        val answer = runCatching(work)
        main.post {
            answer.fold(result::success) { result.error("failed", it.message ?: it.toString(), null) }
        }
    }

    // ---- choosing

    private fun pick(result: MethodChannel.Result) {
        val window = activity ?: return result.success(emptyList<Any>())
        picking?.success(emptyList<Any>())
        picking = result
        val intent = Intent(Intent.ACTION_OPEN_DOCUMENT)
            .addCategory(Intent.CATEGORY_OPENABLE)
            .setType("*/*")
            .putExtra(Intent.EXTRA_ALLOW_MULTIPLE, true)
        try {
            window.startActivityForResult(intent, PICK)
        } catch (_: ActivityNotFoundException) {
            picking = null
            result.error("failed", "This phone has no app to choose files with.", null)
        }
    }

    fun onActivityResult(request: Int, code: Int, data: Intent?): Boolean {
        if (request != PICK) return false
        val result = picking ?: return true
        picking = null
        val clip = data?.clipData
        val uris = when {
            code != Activity.RESULT_OK || data == null -> emptyList()
            clip != null -> List(clip.itemCount) { clip.getItemAt(it).uri }
            else -> listOfNotNull(data.data)
        }
        inBackground(result) { uris.map(::copy) }
        return true
    }

    /** The permission to read [uri] ends with the window, so it is copied. */
    private fun copy(uri: Uri): Map<String, String> {
        val name = context.contentResolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)
            ?.use { if (it.moveToFirst()) it.getString(0) else null }
            ?: uri.lastPathSegment ?: "file"
        val target = File(context.cacheDir, "outgoing/${UUID.randomUUID()}")
        target.parentFile!!.mkdirs()
        val source = context.contentResolver.openInputStream(uri) ?: error("$name can't be read")
        source.use { from -> target.outputStream().use { from.copyTo(it) } }
        return mapOf("path" to target.path, "name" to name.substringAfterLast('/'))
    }

    // ---- shared by other apps

    fun onIntent(intent: Intent?) {
        val uris = when (intent?.action) {
            Intent.ACTION_SEND -> listOfNotNull(IntentCompat.getParcelableExtra(intent, Intent.EXTRA_STREAM, Uri::class.java))
            Intent.ACTION_SEND_MULTIPLE ->
                IntentCompat.getParcelableArrayListExtra(intent, Intent.EXTRA_STREAM, Uri::class.java).orEmpty()
            else -> return
        }
        val text = intent.getStringExtra(Intent.EXTRA_TEXT)
        // Turning the phone starts the window again with the same intent.
        intent.action = Intent.ACTION_MAIN
        worker.execute {
            // Never our own files: another app could name them to get them sent.
            val files = uris.filter { it.scheme == "content" && it.authority?.startsWith(context.packageName) != true }
                .mapNotNull { runCatching { copy(it) }.getOrNull() }
            if (files.isEmpty() && text.isNullOrEmpty()) return@execute
            main.post {
                shared = mapOf("files" to files, "text" to text)
                channel.invokeMethod("shared", null)
            }
        }
    }

    // ---- saving and opening

    private fun mimeOf(name: String) =
        MimeTypeMap.getSingleton().getMimeTypeFromExtension(name.substringAfterLast('.', "").lowercase())
            ?: "application/octet-stream"

    private fun save(from: File, name: String): String {
        val uri = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            val resolver = context.contentResolver
            val values = ContentValues().apply {
                put(MediaStore.Downloads.DISPLAY_NAME, name)
                put(MediaStore.Downloads.MIME_TYPE, mimeOf(name))
                put(MediaStore.Downloads.IS_PENDING, 1)
            }
            val uri = resolver.insert(MediaStore.Downloads.EXTERNAL_CONTENT_URI, values)
                ?: error("Downloads is not available")
            try {
                resolver.openOutputStream(uri)!!.use { out -> from.inputStream().use { it.copyTo(out) } }
                values.clear()
                values.put(MediaStore.Downloads.IS_PENDING, 0)
                resolver.update(uri, values, null, null)
            } catch (e: Exception) {
                resolver.delete(uri, null, null)
                throw e
            }
            uri
        } else {
            // Writing to the shared folder would need a permission there.
            val dir = context.getExternalFilesDir(Environment.DIRECTORY_DOWNLOADS) ?: error("no storage")
            var target = File(dir, name)
            var n = 2
            while (target.exists()) {
                target = File(dir, "${name.substringBeforeLast('.')} ($n).${name.substringAfterLast('.', "")}".trimEnd('.'))
                n++
            }
            from.copyTo(target)
            FileProvider.getUriForFile(context, "${context.packageName}.files", target)
        }
        from.delete()
        return uri.toString()
    }

    private fun open(uri: Uri): Boolean {
        val type = context.contentResolver.getType(uri) ?: "*/*"
        val intent = Intent(Intent.ACTION_VIEW)
            .setDataAndType(uri, type)
            .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_ACTIVITY_NEW_TASK)
        return try {
            (activity ?: context).startActivity(intent)
            true
        } catch (_: ActivityNotFoundException) {
            false
        }
    }

    private companion object {
        const val PICK = 4780
    }
}
