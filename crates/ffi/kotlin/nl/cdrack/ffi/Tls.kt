package nl.cdrack.ffi

import android.content.Context

/**
 * Hands the app's context to rustls-platform-verifier, so the Rust client
 * trusts Android's certificate store (user-added CAs too, when the app's
 * network security config allows them). Call once, before any network
 * call, e.g. in `Application.onCreate`. The app also needs the verifier's
 * Android classes (`rustls-platform-verifier-android`, decision 62).
 */
object Tls {
    init {
        System.loadLibrary("cdrack_ffi")
    }

    @JvmStatic
    external fun init(context: Context)
}
