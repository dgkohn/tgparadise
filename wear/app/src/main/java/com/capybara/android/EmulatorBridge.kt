package com.capybara.android

import androidx.annotation.Keep

@Keep
object EmulatorBridge {
    init {
        System.loadLibrary("android_jni")
    }

    @JvmStatic external fun init(firmwareBytes: ByteArray, keyHex: String, saveDir: String)
    @JvmStatic external fun stepFrame(deltaMs: Long)
    @JvmStatic external fun copyFramebuffer(dest: IntArray): Boolean
    @JvmStatic external fun drainAudio(dest: ShortArray): Int
    @JvmStatic external fun setButton(buttonId: Int, pressed: Boolean)
    @JvmStatic external fun turnDial(steps: Int)
    @JvmStatic external fun saveNow()
}
