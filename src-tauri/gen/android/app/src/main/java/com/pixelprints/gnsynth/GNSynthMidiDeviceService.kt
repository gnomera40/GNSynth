package com.pixelprints.gnsynth

import android.media.midi.MidiDeviceService
import android.media.midi.MidiDeviceStatus
import android.media.midi.MidiReceiver
import android.util.Log

/** Android system-discoverable virtual MIDI device with four output ports. */
class GNSynthMidiDeviceService : MidiDeviceService() {
  override fun onGetInputPortReceivers(): Array<MidiReceiver> = emptyArray()

  override fun onDeviceStatusChanged(status: MidiDeviceStatus) {
    var mask = 0
    for (port in 0 until PORT_COUNT) {
      if (status.getOutputPortOpenCount(port) > 0) mask = mask or (1 shl port)
    }
    AndroidMidiPlayback.setOpenOutputs(mask)
  }

  override fun onCreate() {
    super.onCreate()
    instance = this
    Log.i(TAG, "GNSynth virtual MIDI service ready: $PORT_COUNT output ports")
  }

  override fun onDestroy() {
    if (instance === this) {
      instance = null
      AndroidMidiPlayback.setOpenOutputs(0)
    }
    super.onDestroy()
  }

  companion object {
    const val PORT_COUNT = 4
    private const val TAG = "GNSynthVirtualMIDI"
    @Volatile private var instance: GNSynthMidiDeviceService? = null

    /** Sends app-generated MIDI bytes to clients connected to the selected virtual output. */
    @JvmStatic
    fun sendFromApp(port: Int, bytes: ByteArray, timestamp: Long = System.nanoTime()) {
      val service = instance ?: return
      if (port !in 0 until PORT_COUNT) return
      val receivers = service.outputPortReceivers ?: return
      if (port >= receivers.size) return
      try {
        receivers[port].send(bytes, 0, bytes.size, timestamp)
      } catch (error: Exception) {
        Log.w(TAG, "Could not send MIDI on virtual output $port", error)
      }
    }
  }
}
