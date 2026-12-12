package com.pixelprints.gnsynth

import android.content.Context
import android.content.Intent
import android.content.pm.PackageInfo
import android.content.pm.PackageManager
import android.os.Build
import androidx.core.content.FileProvider
import java.io.File
import java.io.IOException
import java.io.InterruptedIOException
import java.net.URL
import java.security.MessageDigest
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicReference
import javax.net.ssl.HttpsURLConnection

internal object AndroidAppUpdate {
  private val versionPattern = Regex("v?\\d{1,9}\\.\\d{1,9}(?:\\.\\d{1,9})?")
  private val digestPattern = Regex("sha256:[a-f0-9]{64}")
  private val downloadHosts = setOf(
    "github.com", "release-assets.githubusercontent.com", "objects.githubusercontent.com"
  )

  class Download {
    private val cancelled = AtomicBoolean(false)
    val connection = AtomicReference<HttpsURLConnection?>()
    val isCancelled: Boolean get() = cancelled.get()

    fun cancel() {
      if (!cancelled.compareAndSet(false, true)) return
      connection.get()?.let { active -> Thread { runCatching { active.disconnect() } }.start() }
    }

    fun check() {
      if (isCancelled) throw InterruptedIOException("Update download cancelled.")
    }
  }

  @Synchronized
  fun prepare(context: Context, tag: String, assetId: Long, size: Long, digest: String,
              task: Download, progress: (Long) -> Unit): File {
    task.check()
    require(versionPattern.matches(tag) && assetId > 0 && size > 0) { "Invalid GitHub update metadata." }
    require(digest.isEmpty() || digestPattern.matches(digest)) { "Invalid GitHub APK checksum." }
    val directory = File(context.cacheDir, "app-updates")
    if (!directory.isDirectory && !directory.mkdirs()) throw IOException("Could not open the update cache.")
    val apk = File(directory, "$tag-$assetId.apk")
    if (apk.isFile && runCatching { verify(context, apk, tag, size, digest, task) }.isSuccess) {
      task.check()
      progress(size)
      return apk
    }
    task.check()

    val partial = File.createTempFile("update-", ".apk", directory)
    try {
      val url = URL("https://github.com/gnomera40/GNSynth/releases/download/$tag/GNSynth-android-arm64.apk")
      download(url, partial, size, task, progress)
      verify(context, partial, tag, size, digest, task)
      task.check()
      if (!partial.renameTo(apk)) throw IOException("Could not save the verified APK.")
      directory.listFiles()?.filter { it != apk }?.forEach { it.delete() }
      return apk
    } finally {
      partial.delete()
    }
  }

  fun installer(context: Context, apk: File): Intent {
    val uri = FileProvider.getUriForFile(context, "${context.packageName}.fileprovider", apk)
    return Intent(Intent.ACTION_VIEW)
      .setDataAndType(uri, "application/vnd.android.package-archive")
      .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
  }

  private fun download(initialUrl: URL, file: File, size: Long, task: Download, progress: (Long) -> Unit) {
    var url = initialUrl
    repeat(6) {
      if (url.protocol != "https" || url.host !in downloadHosts) {
        throw IOException("GitHub redirected the APK to an unexpected host.")
      }
      val connection = url.openConnection() as HttpsURLConnection
      task.connection.set(connection)
      try {
        task.check()
        connection.instanceFollowRedirects = false
        connection.connectTimeout = 15_000
        connection.readTimeout = 30_000
        val status = connection.responseCode
        if (status in setOf(301, 302, 303, 307, 308)) {
          val location = connection.getHeaderField("Location") ?: throw IOException("Missing GitHub redirect.")
          url = URL(url, location)
          return@repeat
        }
        if (status != 200) throw IOException("GitHub APK download failed (HTTP $status).")
        connection.inputStream.use { input ->
          file.outputStream().buffered().use { output ->
            val buffer = ByteArray(64 * 1024)
            var bytes = 0L
            var lastReport = 0L
            while (true) {
              task.check()
              val count = input.read(buffer)
              if (count < 0) break
              bytes += count
              if (bytes > size) throw IOException("The APK exceeds its GitHub release size.")
              output.write(buffer, 0, count)
              val now = android.os.SystemClock.elapsedRealtime()
              if (bytes == size || now - lastReport >= 200) {
                progress(bytes)
                lastReport = now
              }
            }
          }
        }
        return
      } finally {
        task.connection.compareAndSet(connection, null)
        connection.disconnect()
      }
    }
    throw IOException("Too many GitHub download redirects.")
  }

  @Suppress("DEPRECATION")
  private fun verify(context: Context, apk: File, tag: String, size: Long, digest: String, task: Download) {
    task.check()
    if (apk.length() != size) throw IOException("The APK download is incomplete.")
    if (digest.isNotEmpty()) {
      val hash = MessageDigest.getInstance("SHA-256")
      apk.inputStream().use { input ->
        val buffer = ByteArray(64 * 1024)
        while (true) {
          task.check()
          val count = input.read(buffer)
          if (count < 0) break
          hash.update(buffer, 0, count)
        }
      }
      val actual = hash.digest().joinToString("") { "%02x".format(it) }
      if ("sha256:$actual" != digest) throw IOException("The APK failed its GitHub checksum.")
    }

    task.check()
    val manager = context.packageManager
    val flags = PackageManager.GET_SIGNATURES
    val installed = manager.getPackageInfo(context.packageName, flags)
    val candidate = manager.getPackageArchiveInfo(apk.absolutePath, flags)
      ?: throw IOException("The downloaded file is not a valid APK.")
    if (candidate.packageName != context.packageName || versionCode(candidate) <= versionCode(installed) ||
      versionParts(candidate.versionName.orEmpty()) != versionParts(tag)) {
      throw IOException("The APK is not the advertised newer GNSynth version.")
    }
    val signatures = candidate.signatures?.toSet().orEmpty()
    if (signatures.isEmpty() || signatures != installed.signatures?.toSet()) {
      throw IOException("The APK signing certificate does not match this installation.")
    }
  }

  private fun versionParts(version: String): List<Int>? {
    if (!versionPattern.matches(version)) return null
    val parts = version.removePrefix("v").split('.').map(String::toInt)
    return if (parts.size == 2) parts + 0 else parts
  }

  @Suppress("DEPRECATION")
  private fun versionCode(info: PackageInfo): Long =
    if (Build.VERSION.SDK_INT >= 28) info.longVersionCode else info.versionCode.toLong()
}
