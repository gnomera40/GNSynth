package com.pixelprints.gnsynth

import android.content.Context
import android.app.ActivityManager
import android.os.Build
import java.net.URL
import java.text.SimpleDateFormat
import java.util.Date
import java.util.Locale
import java.util.TimeZone
import java.util.UUID
import java.util.concurrent.Executors
import javax.net.ssl.HttpsURLConnection
import org.json.JSONObject

internal class AlphaDiagnostics(private val context: Context) {
  private val preferences = context.getSharedPreferences("alpha_diagnostics", Context.MODE_PRIVATE)
  private val version = "${BuildConfig.VERSION_NAME}:${BuildConfig.VERSION_CODE}:$REPORT_SCHEMA"
  private val token = BuildConfig.ALPHA_POSTHOG_TOKEN

  private companion object {
    const val REPORT_SCHEMA = 2
    const val GIB = 1_073_741_824L
    val startupStatuses = setOf("ok", "failed", "not_run")
    val libraryErrors = setOf("permission_denied", "storage_full", "archive_missing", "archive_invalid", "other")
    val executor = Executors.newSingleThreadExecutor()
  }

  fun isAvailable(): Boolean = token.isNotEmpty()

  fun isEnabled(): Boolean = isAvailable() && preferences.getBoolean("enabled", true)

  fun setEnabled(enabled: Boolean): Boolean {
    if (!isAvailable()) return false
    preferences.edit().putBoolean("enabled", enabled).apply()
    return isEnabled()
  }

  fun report(rawReport: String) {
    if (!isEnabled() || rawReport.length > 1024) return
    executor.execute {
      if (!isEnabled() || preferences.getString("sent_version", null) == version) return@execute
      try {
        val report = pendingReport(JSONObject(rawReport)) ?: return@execute
        if (isEnabled() && send(report)) {
          preferences.edit().putString("sent_version", version)
            .remove("pending_version").remove("pending_report").apply()
        }
      } catch (_: Exception) {
        // Try the same report on the next launch. Diagnostics never affect startup.
      }
    }
  }

  fun reportUserName(rawName: String) {
    val name = rawName.trim()
    if (name.isEmpty() || name.length > 60 || !isEnabled()) return
    executor.execute {
      if (!isEnabled() || preferences.getString("reported_user_name", null) == name) return@execute
      try {
        val installationId = preferences.getString("user_name_installation_id", null) ?: UUID.randomUUID().toString()
        val pendingId = if (preferences.getString("pending_user_name", null) == name)
          preferences.getString("pending_user_name_id", null) else null
        val eventId = pendingId ?: UUID.randomUUID().toString()
        if (!preferences.edit().putString("user_name_installation_id", installationId)
            .putString("pending_user_name", name).putString("pending_user_name_id", eventId).commit()) return@execute
        val event = JSONObject()
          .put("event", "app_user_name_saved")
          .put("distinct_id", installationId)
          .put("uuid", eventId)
          .put("properties", JSONObject().put("user_name", name)
            .put("app_version", BuildConfig.VERSION_NAME)
            .put("\$process_person_profile", false)
            .put("\$geoip_disable", true))
        if (isEnabled() && send(event.toString())) {
          preferences.edit().putString("reported_user_name", name)
            .remove("pending_user_name").remove("pending_user_name_id").apply()
        }
      } catch (_: Exception) {
        // The frontend retries the saved name on the next launch.
      }
    }
  }

  private fun pendingReport(startup: JSONObject): String? {
    if (preferences.getString("pending_version", null) == version) {
      preferences.getString("pending_report", null)?.let { return it }
    }
    val libraryStatus = startup.optString("library")
    val audioStatus = startup.optString("audio")
    if (libraryStatus !in startupStatuses || audioStatus !in startupStatuses) return null
    val id = UUID.randomUUID().toString()
    val timestamp = SimpleDateFormat("yyyy-MM-dd'T'HH:mm:ss.SSS'Z'", Locale.US).apply {
      timeZone = TimeZone.getTimeZone("UTC")
    }.format(Date())
    val properties = JSONObject()
      .put("manufacturer", Build.MANUFACTURER.take(80))
      .put("phone_model", Build.MODEL.take(80))
      .put("android_version", Build.VERSION.RELEASE.take(24))
      .put("android_api", Build.VERSION.SDK_INT)
      .put("cpu_architecture", Build.SUPPORTED_ABIS.firstOrNull() ?: "unknown")
      .put("cpu_cores_available", Runtime.getRuntime().availableProcessors())
      .put("cpu_soc_model", if (Build.VERSION.SDK_INT >= 31 && Build.SOC_MODEL != Build.UNKNOWN) Build.SOC_MODEL.take(80) else null)
      .put("ram_bucket_gib", memoryBucket())
      .put("app_storage_free_gib_range", storageBucket())
      .put("app_version", BuildConfig.VERSION_NAME)
      .put("app_version_code", BuildConfig.VERSION_CODE)
      .put("report_schema", REPORT_SCHEMA)
      .put("midi_library_status", libraryStatus)
      .put("audio_startup_status", audioStatus)
      .put("startup_ms", roundedTiming(startup, "startupMs"))
      .put("midi_library_ms", roundedTiming(startup, "libraryMs"))
      .put("audio_startup_ms", roundedTiming(startup, "audioMs"))
      .put("midi_library_error_code", if (libraryStatus == "failed")
        startup.optString("libraryError").takeIf { it in libraryErrors } ?: "other" else null)
      .put("startup_error_code", when {
        libraryStatus == "not_run" && audioStatus == "not_run" -> "backend_not_ready"
        libraryStatus == "failed" && audioStatus == "failed" -> "midi_index_and_audio_startup_failed"
        libraryStatus == "failed" -> "midi_index_failed"
        audioStatus == "failed" -> "audio_startup_failed"
        else -> "none"
      })
      .put("\$process_person_profile", false)
      .put("\$geoip_disable", true)
    val report = JSONObject()
      .put("event", "alpha_compatibility_report")
      .put("distinct_id", id)
      .put("uuid", id)
      .put("timestamp", timestamp)
      .put("properties", properties)
      .toString()
    val saved = preferences.edit().putString("pending_version", version)
      .putString("pending_report", report).commit()
    return if (saved) report else null
  }

  private fun roundedTiming(startup: JSONObject, key: String): Int? {
    val duration = startup.optDouble(key)
    return duration.takeIf { it.isFinite() && it >= 0 }
      ?.let { (it.coerceAtMost(600_000.0) / 100).toInt() * 100 }
  }

  private fun memoryBucket(): Int? {
    val manager = context.getSystemService(ActivityManager::class.java) ?: return null
    val memory = ActivityManager.MemoryInfo()
    manager.getMemoryInfo(memory)
    return if (memory.totalMem > 0) (((memory.totalMem + 2 * GIB - 1) / (2 * GIB)) * 2).toInt() else null
  }

  private fun storageBucket(): String = when (context.filesDir.usableSpace / GIB) {
    0L -> "under_1"
    in 1L..3L -> "1_to_under_4"
    in 4L..7L -> "4_to_under_8"
    in 8L..15L -> "8_to_under_16"
    else -> "16_or_more"
  }

  private fun send(report: String): Boolean {
    val body = JSONObject(report).put("api_key", token).toString().toByteArray(Charsets.UTF_8)
    val connection = URL("${BuildConfig.ALPHA_POSTHOG_HOST}/i/v0/e/").openConnection() as HttpsURLConnection
    try {
      connection.requestMethod = "POST"
      connection.instanceFollowRedirects = false
      connection.connectTimeout = 5000
      connection.readTimeout = 5000
      connection.setRequestProperty("Content-Type", "application/json")
      connection.setRequestProperty("User-Agent", "GNSynth-AlphaDiagnostics")
      connection.setFixedLengthStreamingMode(body.size)
      connection.doOutput = true
      connection.outputStream.use { it.write(body) }
      if (connection.responseCode !in 200..299) return false
      val response = JSONObject(connection.inputStream.bufferedReader().use { it.readText() })
      return (response.optInt("status") == 1 || response.optString("status").equals("ok", ignoreCase = true)) &&
        !response.has("quota_limited")
    } finally {
      connection.disconnect()
    }
  }
}
