package com.pixelprints.gnsynth

import java.io.File
import java.io.FileOutputStream
import java.io.IOException
import java.net.HttpURLConnection
import java.security.MessageDigest
import java.util.concurrent.atomic.AtomicBoolean

internal class StarterDownload(
  private val pending: File,
  private val expectedBytes: Long,
  private val expectedHash: String,
  private val connect: () -> HttpURLConnection
) {
  // -1 distinguishes an empty cache from a partial download below one percent.
  fun savedPercent(): Int {
    val bytes = pending.length()
    return if (bytes in 1..expectedBytes) (bytes * 100 / expectedBytes).toInt() else -1
  }

  fun fetch(cancelled: AtomicBoolean, progress: (Int) -> Unit): Boolean {
    if (cancelled.get()) return false
    if (pending.length() > expectedBytes && !pending.delete()) {
      throw IOException("Could not reset the invalid starter library download.")
    }
    val offset = pending.length()
    val remaining = expectedBytes - offset
    if (pending.parentFile!!.usableSpace < remaining) {
      throw IOException("Free at least ${(remaining + 999_999) / 1_000_000} MB to finish the starter library.")
    }
    var lastPercent = (offset * 100 / expectedBytes).toInt()
    progress(lastPercent)
    val buffer = ByteArray(128 * 1024)
    if (remaining > 0) {
      val connection = connect()
      try {
        connection.connectTimeout = 15_000
        connection.readTimeout = 15_000
        connection.setRequestProperty("Accept-Encoding", "identity")
        if (offset > 0) connection.setRequestProperty("Range", "bytes=$offset-")
        val start = when (connection.responseCode) {
          HttpURLConnection.HTTP_PARTIAL -> {
            val range = connection.getHeaderField("Content-Range")
            if (range != "bytes $offset-${expectedBytes - 1}/$expectedBytes") {
              throw IOException("Unexpected download range. Retry to resume the starter library.")
            }
            offset
          }
          HttpURLConnection.HTTP_OK -> 0L
          else -> throw IOException("GitHub could not serve the starter library. Try again later.")
        }
        connection.inputStream.use { source ->
          // Some mirrors return the whole file. Never append a duplicate prefix.
          var position = start
          FileOutputStream(pending, true).use { output ->
            while (!cancelled.get()) {
              val count = source.read(buffer)
              if (count < 0) break
              if (position + count > expectedBytes) throw IOException("The starter library download is larger than expected.")
              val skip = (offset - position).coerceIn(0L, count.toLong()).toInt()
              if (skip < count) output.write(buffer, skip, count - skip)
              position += count
              val percent = (position * 100 / expectedBytes).toInt()
              if (percent > lastPercent) {
                lastPercent = percent
                progress(percent)
              }
            }
          }
        }
      } finally {
        connection.disconnect()
      }
    }
    if (cancelled.get()) return false
    if (pending.length() != expectedBytes) throw IOException("Download interrupted. Resume to finish the starter library.")

    // Check the entire file, including bytes saved by previous app sessions.
    val digest = MessageDigest.getInstance("SHA-256")
    pending.inputStream().use { input ->
      while (!cancelled.get()) {
        val count = input.read(buffer)
        if (count < 0) break
        digest.update(buffer, 0, count)
      }
    }
    if (cancelled.get()) return false
    if (digest.digest().joinToString("") { "%02x".format(it) } != expectedHash) {
      pending.delete()
      throw IOException("The starter library download could not be verified. Download it again.")
    }
    return true
  }
}
