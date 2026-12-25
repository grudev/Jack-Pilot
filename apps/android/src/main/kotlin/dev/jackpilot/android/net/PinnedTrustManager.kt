package dev.jackpilot.android.net

import android.annotation.SuppressLint
import dev.jackpilot.core.Fingerprint
import java.security.cert.CertificateException
import java.security.cert.X509Certificate
import javax.net.ssl.X509TrustManager

/**
 * Trusts the one server that has this key. Its name, dates and issuer don't matter. The TLS code
 * checks separately that the server really holds the key.
 */
// Lint warns about every custom trust manager. This one accepts less than the usual ones.
@SuppressLint("CustomX509TrustManager")
internal class PinnedTrustManager(private val daemon: Fingerprint) : X509TrustManager {
    override fun checkServerTrusted(chain: Array<out X509Certificate>?, authType: String?) {
        val certificate = chain?.firstOrNull()
            ?: throw CertificateException("the server sent no certificate")
        val key = certificate.keyFingerprint()
        if (key != daemon) throw WrongDaemonException(key)
    }

    override fun checkClientTrusted(chain: Array<out X509Certificate>?, authType: String?): Unit =
        throw CertificateException("this app is never a server")

    override fun getAcceptedIssuers(): Array<X509Certificate> = emptyArray()
}

/**
 * The server has another key than the one in the pairing code.
 *
 * @property key what it has shown. It has not proved that it holds it.
 */
internal class WrongDaemonException(val key: Fingerprint) :
    CertificateException("the server's key is not the pinned one")
