package com.pixelprints.gnsynth

/** Delivers playback packets without doing Android MIDI I/O on the audio thread. */
internal object AndroidMidiPlayback {
  init { System.loadLibrary("pixel_synth_lib") }

  private external fun nextPacket(): Long
  external fun setOpenOutputs(mask: Int)
  private const val RESET_PACKET = 1L shl 32
  private var worker: Thread? = null

  @Synchronized
  fun start() {
    if (worker?.isAlive == true) return
    worker = Thread({
      while (true) {
        val packet = nextPacket()
        if (packet == RESET_PACKET) {
          for (port in 0 until GNSynthMidiDeviceService.PORT_COUNT) {
            for (channel in 0..15) {
              send(port, 0xB0 or channel, 64, 0)
              send(port, 0xB0 or channel, 120, 0)
              send(port, 0xB0 or channel, 123, 0)
            }
          }
        } else {
          send(
            (packet shr 24).toInt(),
            (packet and 0xFF).toInt(),
            ((packet shr 8) and 0x7F).toInt(),
            ((packet shr 16) and 0x7F).toInt(),
          )
        }
      }
    }, "GNSynth MIDI output").apply {
      isDaemon = true
      start()
    }
  }

  private fun send(port: Int, status: Int, data1: Int, data2: Int) {
    val kind = status and 0xF0
    val bytes = if (kind == 0xC0 || kind == 0xD0) {
      byteArrayOf(status.toByte(), data1.toByte())
    } else {
      byteArrayOf(status.toByte(), data1.toByte(), data2.toByte())
    }
    GNSynthMidiDeviceService.sendFromApp(port, bytes)
  }
}
