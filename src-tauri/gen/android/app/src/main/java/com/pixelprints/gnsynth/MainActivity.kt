package com.pixelprints.gnsynth

import android.content.Intent
import android.app.AlertDialog
import android.app.PictureInPictureParams
import android.app.PictureInPictureUiState
import android.database.Cursor
import android.content.Context
import android.content.pm.PackageManager
import android.content.res.Configuration
import android.graphics.Color
import android.graphics.Typeface
import android.text.SpannableString
import android.text.TextUtils
import android.text.style.ForegroundColorSpan
import android.os.Build
import android.os.Environment
import android.os.Handler
import android.os.Looper
import android.net.Uri
import android.os.Bundle
import android.provider.DocumentsContract
import android.provider.OpenableColumns
import android.provider.Settings
import android.webkit.JavascriptInterface
import android.webkit.WebView
import android.view.Display
import android.view.Gravity
import android.view.View
import android.widget.FrameLayout
import android.widget.LinearLayout
import android.widget.TextView
import android.util.Rational
import android.util.TypedValue
import androidx.activity.OnBackPressedCallback
import androidx.activity.result.ActivityResultLauncher
import androidx.activity.result.contract.ActivityResultContracts
import androidx.core.view.WindowCompat
import androidx.core.view.ViewCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.WindowInsetsControllerCompat
import androidx.lifecycle.Lifecycle
import java.io.File
import java.io.FileOutputStream
import java.io.IOException
import java.net.HttpURLConnection
import java.net.URL
import java.security.MessageDigest
import java.util.UUID
import java.util.Locale
import java.util.concurrent.Executors
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicReference
import javax.net.ssl.HttpsURLConnection
import kotlin.math.abs
import kotlin.math.roundToInt
import org.json.JSONArray
import org.json.JSONObject

class MainActivity : TauriActivity() {
  private var refreshRateMode = "low"

  @Suppress("DEPRECATION")
  private fun activeDisplay(): Display =
    if (Build.VERSION.SDK_INT >= 30) display ?: windowManager.defaultDisplay else windowManager.defaultDisplay

  private fun refreshModes(): List<Display.Mode> {
    val screen = activeDisplay()
    val current = screen.mode
    return screen.supportedModes.filter {
      it.physicalWidth == current.physicalWidth && it.physicalHeight == current.physicalHeight
    }.ifEmpty { listOf(current) }
  }

  private fun applyRefreshRate() {
    val modes = refreshModes()
    val high = modes.maxOf { it.refreshRate }
    val target = if (refreshRateMode == "high" && high.roundToInt() > 60) high else 60f
    val attributes = window.attributes
    if (Build.VERSION.SDK_INT >= 34) {
      attributes.preferredDisplayModeId = 0
      attributes.preferredRefreshRate = target
    } else {
      val nearest = modes.minBy { abs(it.refreshRate - target) }
      attributes.preferredDisplayModeId = nearest.modeId
      attributes.preferredRefreshRate = 0f
    }
    window.attributes = attributes
  }

  private val appUpdateExecutor = Executors.newSingleThreadExecutor()
  private val appUpdateDownload = AtomicReference<Pair<String, AndroidAppUpdate.Download>?>(null)
  private var pendingAppUpdate: Pair<String, File>? = null
  private val appUpdateSettings = registerForActivityResult(ActivityResultContracts.StartActivityForResult()) {
    val (callbackId, apk) = pendingAppUpdate ?: return@registerForActivityResult
    pendingAppUpdate = null
    if (canInstallAppUpdate()) launchAppInstaller(callbackId, apk)
    else sendPickerResult(callbackId, "dismissed", null)
  }

  private fun canInstallAppUpdate(): Boolean =
    Build.VERSION.SDK_INT < 26 || packageManager.canRequestPackageInstalls()

  private fun launchAppInstaller(callbackId: String, apk: File) {
    try {
      if (!apk.isFile) throw IOException("The APK was removed from the cache. Download it again.")
      startActivity(AndroidAppUpdate.installer(this, apk))
      sendPickerResult(callbackId, "prompted", null)
    } catch (error: Exception) {
      sendPickerResult(callbackId, null, error.message ?: "Could not open the Android installer.")
    }
  }

  private fun promptAppUpdate(callbackId: String, apk: File, version: String) {
    if (!lifecycle.currentState.isAtLeast(Lifecycle.State.RESUMED)) {
      sendPickerResult(callbackId, "ready", null)
      return
    }
    if (canInstallAppUpdate()) {
      launchAppInstaller(callbackId, apk)
      return
    }
    val dismiss = { sendPickerResult(callbackId, "dismissed", null) }
    AlertDialog.Builder(this)
      .setTitle("Install GNSynth $version")
      .setMessage("Allow GNSynth to install updates in Android settings, then confirm installation.")
      .setNegativeButton("Later") { _, _ -> dismiss() }
      .setOnCancelListener { dismiss() }
      .setPositiveButton("Open settings") { _, _ ->
        pendingAppUpdate = callbackId to apk
        try {
          appUpdateSettings.launch(Intent(Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES, Uri.parse("package:$packageName")))
        } catch (error: Exception) {
          pendingAppUpdate = null
          sendPickerResult(callbackId, null, error.message ?: "Could not open Android install settings.")
        }
      }
      .show()
  }

  private val alphaDiagnostics by lazy { AlphaDiagnostics(applicationContext) }
  private val localNetworkPermission = "android.permission.ACCESS_LOCAL_NETWORK"
  private var pendingLocalNetworkCallback: String? = null
  private val localNetworkLauncher = registerForActivityResult(ActivityResultContracts.RequestPermission()) { granted ->
    val callbackId = pendingLocalNetworkCallback ?: return@registerForActivityResult
    pendingLocalNetworkCallback = null
    sendPickerResult(callbackId, null, if (granted) null else "Allow local network access in Android settings to send Wi-Fi MIDI.")
  }
  private lateinit var folderPickerLauncher: ActivityResultLauncher<Uri?>
  private lateinit var midiZipPickerLauncher: ActivityResultLauncher<Array<String>>
  private lateinit var soundFontPickerLauncher: ActivityResultLauncher<Array<String>>
  private var pendingFolderCallback: String? = null
  private var pendingMidiZipCallback: String? = null
  private var pendingSoundFontCallback: String? = null
  private var pendingStorageCallback: String? = null
  private var pendingSharedMidiImport: String? = null
  private var pendingPlaylistMidiImport = false
  private val playlistMidiStaging = AtomicReference<File?>(null)
  private val storageSettingsLauncher = registerForActivityResult(ActivityResultContracts.StartActivityForResult()) {
    finishStorageRequest()
  }
  private val legacyStorageLauncher = registerForActivityResult(ActivityResultContracts.RequestPermission()) {
    finishStorageRequest()
  }
  private val sharedMidiPicker = registerForActivityResult(ActivityResultContracts.OpenMultipleDocuments()) { uris ->
    val callbackId = pendingSharedMidiImport ?: return@registerForActivityResult
    val forPlaylist = pendingPlaylistMidiImport
    pendingSharedMidiImport = null
    if (uris.isEmpty()) {
      sendPickerResult(callbackId, null, null)
      return@registerForActivityResult
    }
    sendPickerImportStarted(callbackId)
    pickerExecutor.execute {
      try {
        val result = if (forPlaylist) stagePlaylistMidiFiles(uris) else importSharedMidiFiles(uris)
        sendPickerResult(callbackId, result, null)
      } catch (error: Exception) {
        sendPickerResult(callbackId, null, error.message ?: "Could not import MIDI files.")
      }
    }
  }
  private var pickerWebView: WebView? = null
  private val sectionBackCallback = object : OnBackPressedCallback(true) {
    private var waitingForWebView = false

    override fun handleOnBackPressed() {
      val webView = pickerWebView ?: return
      if (waitingForWebView) return

      waitingForWebView = true
      webView.evaluateJavascript("window.__gnsynthHandleAndroidBack?.() === true") { handled ->
        waitingForWebView = false
        if (handled == "true" || isFinishing || isDestroyed || pickerWebView !== webView) {
          return@evaluateJavascript
        }
        isEnabled = false
        try {
          onBackPressedDispatcher.onBackPressed()
        } finally {
          isEnabled = true
        }
      }
    }
  }
  private val pickerExecutor = Executors.newSingleThreadExecutor()
  private val starterLibraryExecutor = Executors.newSingleThreadExecutor()
  private val starterLibraryDownload = AtomicReference<AtomicBoolean?>()
  private val displayPreferences by lazy { getSharedPreferences("display", Context.MODE_PRIVATE) }
  private val supportsLyricsPip by lazy {
    Build.VERSION.SDK_INT >= Build.VERSION_CODES.O &&
      packageManager.hasSystemFeature(PackageManager.FEATURE_PICTURE_IN_PICTURE)
  }
  private var playingTimedLyrics = false
  private var lyricsPipArmed = false
  private var pipLyricPanel: LinearLayout? = null
  private var pipCurrentLyric = ""
  private var pipUpcomingLyric = ""
  private var pipHighlightedWord = -1
  private var pipFont = "Inter"
  private var pipSurfaceColor = Color.rgb(25, 29, 35)
  private var pipTextColor = Color.rgb(240, 243, 246)
  private var pipMutedColor = Color.rgb(170, 182, 196)
  private var pipAccentColor = Color.rgb(255, 173, 100)
  private var lastPipLyrics: String? = null
  private val pipHandler = Handler(Looper.getMainLooper())
  private val pipLyricUpdates = object : Runnable {
    override fun run() {
      refreshPipLyrics()
      pipHandler.postDelayed(this, if (lyricsPipArmed || isInPictureInPictureMode) 50L else 120L)
    }
  }

  private external fun readFloatingLyrics(): String?

  private fun refreshPipLyrics() {
    val next = readFloatingLyrics() ?: return
    if (next == lastPipLyrics) return
    lastPipLyrics = next
    val snapshot = JSONObject(next)
    playingTimedLyrics = snapshot.getBoolean("playing")
    pipCurrentLyric = snapshot.getString("current")
    pipUpcomingLyric = snapshot.getString("upcoming")
    pipHighlightedWord = snapshot.optInt("highlightedWord", -1)
    if (pipLyricPanel?.visibility == View.VISIBLE) renderPipLyrics()
    updateLyricsPipEligibility()
  }

  private fun lyricsPipEnabled(): Boolean =
    supportsLyricsPip && displayPreferences.getBoolean("floatingLyrics", true)

  private fun updateLyricsPipEligibility() {
    val armed = lyricsPipEnabled() && playingTimedLyrics
    if (armed == lyricsPipArmed) return
    lyricsPipArmed = armed
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
      setPictureInPictureParams(
        PictureInPictureParams.Builder()
          .setAspectRatio(Rational(2, 1))
          .setAutoEnterEnabled(armed)
          .setSeamlessResizeEnabled(false)
          .build()
      )
    }
  }

  override fun onUserLeaveHint() {
    super.onUserLeaveHint()
    if (supportsLyricsPip) refreshPipLyrics()
    if (Build.VERSION.SDK_INT in Build.VERSION_CODES.O until Build.VERSION_CODES.S &&
      lyricsPipArmed && !isInPictureInPictureMode && !isFinishing
    ) {
      enterPictureInPictureMode(
        PictureInPictureParams.Builder().setAspectRatio(Rational(2, 1)).build()
      )
    }
  }

  override fun onPictureInPictureUiStateChanged(pipState: PictureInPictureUiState) {
    super.onPictureInPictureUiStateChanged(pipState)
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.VANILLA_ICE_CREAM && pipState.isTransitioningToPip) {
      showPipLyrics(true)
    }
  }

  override fun onPictureInPictureModeChanged(isInPictureInPictureMode: Boolean, newConfig: Configuration) {
    super.onPictureInPictureModeChanged(isInPictureInPictureMode, newConfig)
    showPipLyrics(isInPictureInPictureMode)
  }

  private fun showPipLyrics(show: Boolean) {
    if (show) {
      val panel = pipLyricPanel ?: LinearLayout(this).apply {
        orientation = LinearLayout.VERTICAL
        gravity = Gravity.CENTER
        val inset = (8 * resources.displayMetrics.density).roundToInt()
        val lyricGap = (4 * resources.displayMetrics.density).roundToInt()
        setPadding(inset, inset, inset, inset)
        for (current in listOf(true, false)) {
          addView(TextView(this@MainActivity).apply {
            gravity = Gravity.CENTER_HORIZONTAL or (if (current) Gravity.BOTTOM else Gravity.TOP)
            includeFontPadding = false
            maxLines = 2
            ellipsize = TextUtils.TruncateAt.END
            setAutoSizeTextTypeUniformWithConfiguration(
              10, if (current) 28 else 20, 1, TypedValue.COMPLEX_UNIT_SP
            )
          }, LinearLayout.LayoutParams(-1, 0, 1f).apply {
            if (!current) topMargin = lyricGap
          })
        }
        addContentView(this, FrameLayout.LayoutParams(-1, -1))
        pipLyricPanel = this
      }
      applyPipAppearance(panel)
      renderPipLyrics()
      panel.visibility = View.VISIBLE
    } else {
      pipLyricPanel?.visibility = View.GONE
    }
  }

  private fun applyPipAppearance(panel: LinearLayout) {
    val fontAsset = when (pipFont) {
      "Roboto Condensed" -> "roboto-condensed.ttf"
      "Nunito" -> "nunito.ttf"
      "Lora" -> "lora.ttf"
      "IBM Plex Mono" -> "ibmplexmono.ttf"
      else -> null
    }
    val family = when (pipFont) {
      "Serif", "Times New Roman" -> Typeface.SERIF
      "Monospace" -> Typeface.MONOSPACE
      else -> Typeface.SANS_SERIF
    }
    val font = fontAsset?.let { Typeface.createFromAsset(assets, it) } ?: family
    panel.setBackgroundColor(pipSurfaceColor)
    (panel.getChildAt(0) as TextView).apply {
      setTextColor(pipTextColor)
      setTypeface(font, Typeface.BOLD)
    }
    (panel.getChildAt(1) as TextView).apply {
      setTextColor(pipMutedColor)
      setTypeface(font, Typeface.NORMAL)
    }
  }

  private fun renderPipLyrics() {
    val panel = pipLyricPanel ?: return
    val current = pipCurrentLyric.uppercase(Locale.ROOT)
    val text = SpannableString(current)
    if (pipHighlightedWord >= 0) {
      Regex("\\S+").findAll(current).elementAtOrNull(pipHighlightedWord)?.range?.let { word ->
        text.setSpan(ForegroundColorSpan(pipAccentColor), word.first, word.last + 1, 0)
      }
    }
    (panel.getChildAt(0) as TextView).text = text
    (panel.getChildAt(1) as TextView).text = pipUpcomingLyric.uppercase(Locale.ROOT)
  }

  override fun onCreate(savedInstanceState: Bundle?) {
    super.onCreate(savedInstanceState)
    AndroidMidiPlayback.start()
    applySystemBarVisibility()

    // Android's Storage Access Framework returns content:// URIs. Copy the
    // selected files into app-private storage so the existing Rust engine can
    // continue using ordinary filesystem paths without changing desktop code.
    folderPickerLauncher =
      registerForActivityResult(ActivityResultContracts.OpenDocumentTree()) { uri ->
        val callbackId = pendingFolderCallback
        pendingFolderCallback = null
        if (callbackId == null) return@registerForActivityResult
        if (uri == null) {
          sendPickerResult(callbackId, null, null)
        } else {
          sendPickerImportStarted(callbackId)
          pickerExecutor.execute {
            try {
              try {
                contentResolver.takePersistableUriPermission(
                  uri,
                  Intent.FLAG_GRANT_READ_URI_PERMISSION
                )
              } catch (_: SecurityException) {
                // We copy immediately; a persistable grant is not required.
              }
              val localPath = copyMidiFolder(uri)
              sendPickerResult(callbackId, localPath, null)
            } catch (error: Exception) {
              sendPickerResult(callbackId, null, error.message ?: "Could not import this MIDI folder.")
            }
          }
        }
      }

    midiZipPickerLauncher =
      registerForActivityResult(ActivityResultContracts.OpenDocument()) { uri ->
        val callbackId = pendingMidiZipCallback
        pendingMidiZipCallback = null
        if (callbackId == null) return@registerForActivityResult
        if (uri == null) {
          sendPickerResult(callbackId, null, null)
        } else {
          sendPickerImportStarted(callbackId)
          pickerExecutor.execute {
            try {
              val localPath = copyMidiZip(uri)
              sendPickerResult(callbackId, localPath, null)
            } catch (error: Exception) {
              sendPickerResult(callbackId, null, error.message ?: "Could not import this MIDI ZIP archive.")
            }
          }
        }
      }

    soundFontPickerLauncher =
      registerForActivityResult(ActivityResultContracts.OpenDocument()) { uri ->
        val callbackId = pendingSoundFontCallback
        pendingSoundFontCallback = null
        if (callbackId == null) return@registerForActivityResult
        if (uri == null) {
          sendPickerResult(callbackId, null, null)
        } else {
          sendPickerImportStarted(callbackId)
          pickerExecutor.execute {
            try {
              val localPath = copySoundFont(uri)
              sendPickerResult(callbackId, localPath, null)
            } catch (error: Exception) {
              sendPickerResult(callbackId, null, error.message ?: "Could not import this SoundFont.")
            }
          }
        }
      }
  }

  private fun isStatusBarHidden(): Boolean = displayPreferences.getBoolean("hideStatusBar", true)

  private fun applySystemBarVisibility() {
    val controller = WindowCompat.getInsetsController(window, window.decorView)
    controller.systemBarsBehavior = WindowInsetsControllerCompat.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
    controller.hide(WindowInsetsCompat.Type.navigationBars())
    if (isStatusBarHidden()) {
      controller.hide(WindowInsetsCompat.Type.statusBars())
    } else {
      controller.show(WindowInsetsCompat.Type.statusBars())
    }
    pickerWebView?.post { publishStatusBarOverlap() }
  }

  private fun publishStatusBarOverlap() {
    val webView = pickerWebView ?: return
    val decor = window.decorView
    val statusBarHeight = ViewCompat.getRootWindowInsets(decor)
      ?.getInsetsIgnoringVisibility(WindowInsetsCompat.Type.statusBars())?.top ?: 0
    val decorPosition = IntArray(2)
    val webPosition = IntArray(2)
    decor.getLocationOnScreen(decorPosition)
    webView.getLocationOnScreen(webPosition)
    val overlap = (decorPosition[1] + statusBarHeight - webPosition[1]).coerceAtLeast(0)
    val cssPixels = overlap / resources.displayMetrics.density
    webView.evaluateJavascript(
      "document.documentElement?.style.setProperty('--android-status-bar-overlap', '${cssPixels}px');",
      null
    )
  }

  override fun onWindowFocusChanged(hasFocus: Boolean) {
    super.onWindowFocusChanged(hasFocus)
    if (hasFocus) {
      if (!isInPictureInPictureMode) showPipLyrics(false)
      applySystemBarVisibility()
    }
  }

  override fun onResume() {
    super.onResume()
    applySystemBarVisibility()
    applyRefreshRate()
  }

  override fun onStart() {
    super.onStart()
    if (supportsLyricsPip) pipLyricUpdates.run()
  }

  override fun onStop() {
    pipHandler.removeCallbacks(pipLyricUpdates)
    super.onStop()
  }

  override fun onWebViewCreate(webView: WebView) {
    pickerWebView = webView
    // Keep labels at their CSS sizes so they fit inside the app's controls.
    webView.settings.textZoom = 100
    webView.isVerticalScrollBarEnabled = false
    webView.isHorizontalScrollBarEnabled = false
    webView.addJavascriptInterface(AndroidPickerBridge(), "GNSynthAndroid")
    webView.addOnLayoutChangeListener { _, _, _, _, _, _, _, _, _ -> publishStatusBarOverlap() }
    sectionBackCallback.remove()
    onBackPressedDispatcher.addCallback(this, sectionBackCallback)
  }

  inner class AndroidPickerBridge {
    @JavascriptInterface
    fun supportsFloatingLyrics(): Boolean = supportsLyricsPip

    @JavascriptInterface
    fun isFloatingLyricsEnabled(): Boolean = lyricsPipEnabled()

    @JavascriptInterface
    fun setFloatingLyricsEnabled(enabled: Boolean) {
      displayPreferences.edit().putBoolean("floatingLyrics", enabled).apply()
      runOnUiThread { updateLyricsPipEligibility() }
    }

    @JavascriptInterface
    fun setFloatingLyricsAppearance(font: String, surface: String, text: String, muted: String, accent: String) {
      val colors = runCatching { listOf(surface, text, muted, accent).map(Color::parseColor) }.getOrNull() ?: return
      runOnUiThread {
        pipFont = font
        pipSurfaceColor = colors[0]
        pipTextColor = colors[1]
        pipMutedColor = colors[2]
        pipAccentColor = colors[3]
        pipLyricPanel?.let { applyPipAppearance(it) }
        renderPipLyrics()
      }
    }

    @JavascriptInterface
    fun getMaxRefreshRate(): Int = refreshModes().maxOf { it.refreshRate }.roundToInt()

    @JavascriptInterface
    fun setRefreshRateMode(mode: String) {
      if (mode != "low" && mode != "high") return
      runOnUiThread {
        refreshRateMode = mode
        applyRefreshRate()
      }
    }

    @JavascriptInterface
    fun installUpdate(callbackId: String, tag: String, assetId: Long, size: Long, digest: String) {
      val task = AndroidAppUpdate.Download()
      val request = callbackId to task
      if (!appUpdateDownload.compareAndSet(null, request)) {
        sendPickerResult(callbackId, null, "An update download is already in progress.")
        return
      }
      appUpdateExecutor.execute {
        val result = runCatching {
          AndroidAppUpdate.prepare(applicationContext, tag, assetId, size, digest, task) { bytes ->
            val id = JSONObject.quote(callbackId)
            runOnUiThread {
              if (appUpdateDownload.get() === request && !task.isCancelled) {
                pickerWebView?.evaluateJavascript("window.__gnsynthUpdateProgress?.($id,$bytes,$size)", null)
              }
            }
          }
        }
        runOnUiThread {
          appUpdateDownload.compareAndSet(request, null)
          val id = JSONObject.quote(callbackId)
          pickerWebView?.evaluateJavascript("window.__gnsynthUpdateDownloadFinished?.($id)", null)
          when {
            task.isCancelled -> sendPickerResult(callbackId, "cancelled", null)
            result.isFailure -> sendPickerResult(callbackId, null, result.exceptionOrNull()?.message ?: "Could not prepare the APK.")
            else -> promptAppUpdate(callbackId, result.getOrThrow(), tag.removePrefix("v"))
          }
        }
      }
    }

    @JavascriptInterface
    fun cancelAppUpdate(callbackId: String): Boolean {
      val (id, task) = appUpdateDownload.get() ?: return false
      if (id != callbackId) return false
      task.cancel()
      return true
    }

    @JavascriptInterface
    fun isAlphaDiagnosticsAvailable(): Boolean = alphaDiagnostics.isAvailable()

    @JavascriptInterface
    fun isAlphaDiagnosticsEnabled(): Boolean = alphaDiagnostics.isEnabled()

    @JavascriptInterface
    fun setAlphaDiagnosticsEnabled(enabled: Boolean): Boolean = alphaDiagnostics.setEnabled(enabled)

    @JavascriptInterface
    fun reportAlphaStartup(report: String) {
      alphaDiagnostics.report(report)
    }

    @JavascriptInterface
    fun reportUserName(name: String) {
      alphaDiagnostics.reportUserName(name)
    }

    @JavascriptInterface
    fun pickSharedMidiFiles(callbackId: String) = launchMidiFilePicker(callbackId, false)

    @JavascriptInterface
    fun pickPlaylistMidiFiles(callbackId: String) = launchMidiFilePicker(callbackId, true)

    @JavascriptInterface
    fun releasePlaylistMidiFiles() {
      playlistMidiStaging.getAndSet(null)?.let { directory ->
        pickerExecutor.execute { directory.deleteRecursively() }
      }
    }

    private fun launchMidiFilePicker(callbackId: String, forPlaylist: Boolean) {
      runOnUiThread {
        pendingSharedMidiImport = callbackId
        pendingPlaylistMidiImport = forPlaylist
        try {
          sharedMidiPicker.launch(arrayOf("*/*"))
        } catch (error: Exception) {
          pendingSharedMidiImport = null
          sendPickerResult(callbackId, null, error.message ?: "Could not open the MIDI picker.")
        }
      }
    }

    @JavascriptInterface
    fun getSharedMidiFolder(callbackId: String) = sendSharedMidiFolder(callbackId)

    @JavascriptInterface
    fun requestMidiStorage(callbackId: String) {
      runOnUiThread {
        if (hasMidiStorageAccess()) {
          sendSharedMidiFolder(callbackId)
        } else {
          pendingStorageCallback = callbackId
          try {
            if (Build.VERSION.SDK_INT >= 30) {
              storageSettingsLauncher.launch(Intent(
                Settings.ACTION_MANAGE_APP_ALL_FILES_ACCESS_PERMISSION,
                Uri.fromParts("package", packageName, null)
              ))
            } else {
              legacyStorageLauncher.launch(android.Manifest.permission.WRITE_EXTERNAL_STORAGE)
            }
          } catch (error: Exception) {
            pendingStorageCallback = null
            sendPickerResult(callbackId, null, error.message ?: "Could not open storage settings.")
          }
        }
      }
    }

    @JavascriptInterface
    fun getStarterLibrary(callbackId: String) {
      sendPickerResult(callbackId, starterLibraryFile().takeIf { it.isFile }?.absolutePath, null)
    }

    @JavascriptInterface
    fun downloadStarterLibrary(callbackId: String) {
      val cancelled = AtomicBoolean()
      if (!starterLibraryDownload.compareAndSet(null, cancelled)) {
        sendPickerResult(callbackId, null, "The starter library is already downloading.")
        return
      }
      starterLibraryExecutor.execute {
        try {
          val archive = downloadStarterArchive(cancelled)
          starterLibraryDownload.set(null)
          sendPickerResult(callbackId, archive?.absolutePath, null)
        } catch (error: Exception) {
          starterLibraryDownload.set(null)
          sendPickerResult(callbackId, null, if (cancelled.get()) null else
            error.message ?: "Could not download the starter library.")
        }
      }
    }

    @JavascriptInterface
    fun cancelStarterLibraryDownload() {
      starterLibraryDownload.get()?.set(true)
    }

    @JavascriptInterface
    fun requestLocalNetworkAccess(callbackId: String) {
      runOnUiThread {
        if (Build.VERSION.SDK_INT < 37 || applicationInfo.targetSdkVersion < 37 ||
          checkSelfPermission(localNetworkPermission) == PackageManager.PERMISSION_GRANTED) {
          sendPickerResult(callbackId, null, null)
        } else {
          pendingLocalNetworkCallback = callbackId
          localNetworkLauncher.launch(localNetworkPermission)
        }
      }
    }

    @JavascriptInterface
    fun getStatusBarHidden(): Boolean = isStatusBarHidden()

    @JavascriptInterface
    fun refreshStatusBarOverlap() {
      runOnUiThread { publishStatusBarOverlap() }
    }

    @JavascriptInterface
    fun setStatusBarHidden(hidden: Boolean) {
      displayPreferences.edit().putBoolean("hideStatusBar", hidden).apply()
      runOnUiThread { applySystemBarVisibility() }
    }

    @JavascriptInterface
    fun pickMidiFolder(callbackId: String) {
      runOnUiThread {
        pendingFolderCallback = callbackId
        folderPickerLauncher.launch(null)
      }
    }

    @JavascriptInterface
    fun pickMidiZip(callbackId: String) {
      runOnUiThread {
        pendingMidiZipCallback = callbackId
        midiZipPickerLauncher.launch(arrayOf("application/zip", "application/x-zip-compressed", "*/*"))
      }
    }

    @JavascriptInterface
    fun pickSoundFont(callbackId: String) {
      runOnUiThread {
        pendingSoundFontCallback = callbackId
        soundFontPickerLauncher.launch(arrayOf("*/*"))
      }
    }
  }

  private fun sendPickerImportStarted(callbackId: String) {
    val id = JSONObject.quote(callbackId)
    pickerWebView?.evaluateJavascript("window.__gnsynthAndroidPickerImportStarted?.($id);", null)
  }

  private fun sendPickerResult(callbackId: String, path: String?, error: String?) {
    val payload = JSONObject()
      .put("id", callbackId)
      .put("path", path ?: JSONObject.NULL)
      .put("error", error ?: JSONObject.NULL)
      .toString()

    runOnUiThread {
      pickerWebView?.evaluateJavascript(
        "window.__gnsynthAndroidPickerResult && window.__gnsynthAndroidPickerResult($payload);",
        null
      )
    }
  }

  private fun hasMidiStorageAccess(): Boolean = if (Build.VERSION.SDK_INT >= 30) {
    Environment.isExternalStorageManager()
  } else {
    checkSelfPermission(android.Manifest.permission.WRITE_EXTERNAL_STORAGE) == PackageManager.PERMISSION_GRANTED
  }

  private fun finishStorageRequest() {
    val callbackId = pendingStorageCallback ?: return
    pendingStorageCallback = null
    sendSharedMidiFolder(callbackId)
  }

  private fun sendSharedMidiFolder(callbackId: String) {
    pickerExecutor.execute {
      try {
        sendPickerResult(callbackId, sharedMidiDirectory()?.absolutePath, null)
      } catch (error: Exception) {
        sendPickerResult(callbackId, null, error.message ?: "Could not open the shared MIDI folder.")
      }
    }
  }

  @Suppress("DEPRECATION")
  private fun sharedMidiDirectory(): File? {
    if (!hasMidiStorageAccess()) return null
    val directory = File(Environment.getExternalStorageDirectory(), "GNSynth/Midi Files")
    if (!directory.isDirectory && !directory.mkdirs() && !directory.isDirectory) {
      throw IOException("Could not create GNSynth/Midi Files.")
    }
    return directory
  }

  private fun importSharedMidiFiles(uris: List<Uri>): String {
    val directory = sharedMidiDirectory() ?: throw IOException("Allow storage access first.")
    val files = uris.map { uri ->
      val name = queryDisplayName(uri) ?: throw IOException("Could not read the MIDI filename.")
      if (name.substringAfterLast('.', "").lowercase() !in setOf("mid", "midi")) {
        throw IOException("Select .mid or .midi files.")
      }
      uri to safeName(name)
    }
    for ((uri, name) in files) {
      val destination = uniqueDestination(directory, name)
      val pending = File.createTempFile("import-", ".part", directory)
      try {
        val source = contentResolver.openInputStream(uri) ?: throw IOException("Could not open $name.")
        source.use { input -> pending.outputStream().use { input.copyTo(it) } }
        if (!pending.renameTo(destination)) throw IOException("Could not save $name.")
      } finally {
        pending.delete()
      }
    }
    return directory.absolutePath
  }

  private fun stagePlaylistMidiFiles(uris: List<Uri>): String {
    val directory = File(cacheDir, "playlist-midi-${UUID.randomUUID()}")
    if (!directory.mkdir()) throw IOException("Could not prepare MIDI import.")
    val paths = JSONArray()
    try {
      for ((index, uri) in uris.withIndex()) {
        val name = queryDisplayName(uri)?.substringAfterLast('/')?.substringAfterLast('\\') ?: continue
        if (name.substringAfterLast('.', "").lowercase() !in setOf("mid", "midi")) continue
        val entryDirectory = File(directory, index.toString())
        if (!entryDirectory.mkdir()) throw IOException("Could not stage $name.")
        val file = File(entryDirectory, name)
        val input = contentResolver.openInputStream(uri) ?: throw IOException("Could not open $name.")
        input.use { source -> file.outputStream().use { source.copyTo(it) } }
        paths.put(file.absolutePath)
      }
      playlistMidiStaging.getAndSet(directory)?.deleteRecursively()
      return JSONObject().put("paths", paths).put("skipped", uris.size - paths.length()).toString()
    } catch (error: Exception) {
      directory.deleteRecursively()
      throw error
    }
  }

  private fun copyMidiFolder(treeUri: Uri): String {
    val documentId = DocumentsContract.getTreeDocumentId(treeUri)
    val folderLabel = documentId.substringAfterLast(':').substringAfterLast('/')
      .ifBlank { "MIDI Library" }
    val target = File(
      filesDir,
      "GNSynth/MIDI Libraries/${safeName(folderLabel)}"
    )

    // Re-importing the same folder refreshes its local snapshot rather than
    // leaving deleted source songs in the indexed library.
    if (target.exists() && !target.deleteRecursively()) {
      throw IOException("Could not refresh the existing imported MIDI folder.")
    }
    if (!target.mkdirs() && !target.isDirectory) {
      throw IOException("Could not create GNSynth's local MIDI library folder.")
    }

    val copied = copyMidiChildren(treeUri, documentId, target)
    if (copied == 0) {
      target.deleteRecursively()
      throw IOException("No .mid or .midi files were found in the selected folder.")
    }
    return target.absolutePath
  }

  private fun copyMidiChildren(treeUri: Uri, parentDocumentId: String, target: File): Int {
    val childrenUri = DocumentsContract.buildChildDocumentsUriUsingTree(
      treeUri,
      parentDocumentId
    )
    val projection = arrayOf(
      DocumentsContract.Document.COLUMN_DOCUMENT_ID,
      DocumentsContract.Document.COLUMN_DISPLAY_NAME,
      DocumentsContract.Document.COLUMN_MIME_TYPE
    )

    var copied = 0
    val cursor: Cursor = contentResolver.query(
      childrenUri,
      projection,
      null,
      null,
      null
    ) ?: throw IOException("Android could not read the selected folder.")

    cursor.use { rows ->
      val idColumn = rows.getColumnIndexOrThrow(DocumentsContract.Document.COLUMN_DOCUMENT_ID)
      val nameColumn = rows.getColumnIndexOrThrow(DocumentsContract.Document.COLUMN_DISPLAY_NAME)
      val mimeColumn = rows.getColumnIndexOrThrow(DocumentsContract.Document.COLUMN_MIME_TYPE)

      while (rows.moveToNext()) {
        val childId = rows.getString(idColumn) ?: continue
        val displayName = rows.getString(nameColumn) ?: "Untitled"
        val mimeType = rows.getString(mimeColumn) ?: ""

        if (mimeType == DocumentsContract.Document.MIME_TYPE_DIR) {
          copied += copyMidiChildren(treeUri, childId, target)
        } else {
          val extension = displayName.substringAfterLast('.', "").lowercase()
          if (extension == "mid" || extension == "midi") {
            val sourceUri = DocumentsContract.buildDocumentUriUsingTree(treeUri, childId)
            val destination = uniqueDestination(target, safeName(displayName))
            val input = contentResolver.openInputStream(sourceUri)
              ?: throw IOException("Could not open $displayName.")
            input.use { source ->
              FileOutputStream(destination).use { output -> source.copyTo(output) }
            }
            copied++
          }
        }
      }
    }
    return copied
  }

  private fun starterLibraryFile() = File(filesDir, "GNSynth/Bundled MIDI/starter-library.zip")

  private fun downloadStarterArchive(cancelled: AtomicBoolean): File? = synchronized(MainActivity::class.java) {
    if (cancelled.get()) return@synchronized null
    val archive = starterLibraryFile()
    val directory = archive.parentFile ?: throw IOException("Starter library folder is unavailable.")
    if (!directory.isDirectory && !directory.mkdirs() && !directory.isDirectory) {
      throw IOException("Could not create the starter library folder.")
    }
    val pending = File(directory, "starter-library.zip.part")
    pending.delete()
    val expectedBytes = 503_565_543L
    if (directory.usableSpace < expectedBytes) throw IOException("Free at least 504 MB to download the starter library.")
    val expectedHash = "8bb03c3316e6a134645940a46884fbc1a9cceb1c59f6d900f096172369e67a7a"
    val url = URL("https://github.com/gnomera40/GNSynth/releases/download/starter-library-v1/starter-library.zip")
    val connection = url.openConnection() as HttpsURLConnection
    connection.connectTimeout = 15_000
    connection.readTimeout = 15_000
    try {
      if (connection.responseCode != HttpURLConnection.HTTP_OK) {
        throw IOException("GitHub could not serve the starter library. Try again later.")
      }
      val digest = MessageDigest.getInstance("SHA-256")
      var total = 0L
      var lastPercent = 0
      connection.inputStream.use { source ->
        pending.outputStream().use { output ->
          val buffer = ByteArray(128 * 1024)
          while (!cancelled.get()) {
            val count = source.read(buffer)
            if (count < 0) break
            total += count
            if (total > expectedBytes) throw IOException("The starter library download is larger than expected.")
            digest.update(buffer, 0, count)
            output.write(buffer, 0, count)
            val percent = (total * 100 / expectedBytes).toInt()
            if (percent != lastPercent) {
              lastPercent = percent
              runOnUiThread {
                pickerWebView?.evaluateJavascript("window.__gnsynthStarterLibraryProgress?.($percent)", null)
              }
            }
          }
        }
      }
      if (cancelled.get()) return@synchronized null
      val hash = digest.digest().joinToString("") { "%02x".format(it) }
      if (total != expectedBytes || hash != expectedHash) {
        throw IOException("The starter library download could not be verified. Try again.")
      }
      android.system.Os.rename(pending.absolutePath, archive.absolutePath)
      archive
    } finally {
      connection.disconnect()
      pending.delete()
    }
  }

  private fun copyMidiZip(uri: Uri): String {
    val displayName = queryDisplayName(uri) ?: "MIDI Library.zip"
    if (!displayName.lowercase().endsWith(".zip")) {
      throw IOException("Please select a .zip MIDI archive.")
    }
    val directory = File(filesDir, "GNSynth/MIDI Archives")
    if (!directory.exists() && !directory.mkdirs()) {
      throw IOException("Could not create GNSynth's MIDI Archives folder.")
    }
    val destination = File(directory, safeName(displayName))
    val input = contentResolver.openInputStream(uri)
      ?: throw IOException("Android could not open the selected ZIP archive.")
    input.use { source ->
      FileOutputStream(destination, false).use { output -> source.copyTo(output) }
    }
    return destination.absolutePath
  }

  private fun copySoundFont(uri: Uri): String {
    val displayName = queryDisplayName(uri) ?: "SoundFont.sf2"
    val extension = displayName.substringAfterLast('.', "").lowercase()
    if (extension != "sf2" && extension != "sf3") {
      throw IOException("Please select an .sf2 or .sf3 SoundFont file.")
    }

    val directory = File(filesDir, "GNSynth/SoundFonts")
    if (!directory.exists() && !directory.mkdirs()) {
      throw IOException("Could not create GNSynth's SoundFonts folder.")
    }

    val destination = File(directory, safeName(displayName))
    val input = contentResolver.openInputStream(uri)
      ?: throw IOException("Android could not open the selected SoundFont.")
    input.use { source ->
      FileOutputStream(destination, false).use { output -> source.copyTo(output) }
    }
    return destination.absolutePath
  }

  private fun queryDisplayName(uri: Uri): String? {
    val cursor = contentResolver.query(
      uri,
      arrayOf(OpenableColumns.DISPLAY_NAME),
      null,
      null,
      null
    ) ?: return null

    cursor.use {
      return if (it.moveToFirst()) {
        it.getString(it.getColumnIndexOrThrow(OpenableColumns.DISPLAY_NAME))
      } else {
        null
      }
    }
  }

  private fun uniqueDestination(directory: File, fileName: String): File {
    val original = File(fileName)
    val extension = original.extension
    val baseName = original.nameWithoutExtension
    var candidate = File(directory, fileName)
    var suffix = 2
    while (candidate.exists()) {
      val nextName = if (extension.isEmpty()) {
        "$baseName ($suffix)"
      } else {
        "$baseName ($suffix).$extension"
      }
      candidate = File(directory, nextName)
      suffix++
    }
    return candidate
  }

  private fun safeName(value: String): String {
    val leaf = File(value).name
    return leaf.replace(Regex("[^A-Za-z0-9._() -]"), "_").ifBlank { "ImportedFile" }
  }

  override fun onDestroy() {
    appUpdateDownload.get()?.second?.cancel()
    appUpdateExecutor.shutdown()
    starterLibraryDownload.get()?.set(true)
    starterLibraryExecutor.shutdown()
    pickerExecutor.shutdown()
    super.onDestroy()
  }
}
