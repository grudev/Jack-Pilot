package dev.jackpilot.android.net

import dev.jackpilot.core.Fingerprint
import java.security.cert.X509Certificate
import javax.net.ssl.HostnameVerifier
import javax.net.ssl.SSLSession

/**
 * Remembers which key the other side of one connection has proved to hold.
 *
 * [PinnedTrustManager] sees the certificate too early for this: the signature that proves the key
 * comes after it, and anybody can send a copy of the Mac's certificate. OkHttp asks for the host
 * name when the handshake is done, so what is seen here is proved. The name itself says nothing, so
 * the key is checked again in its place.
 */
internal class ProvenKey(private val daemon: Fingerprint) : HostnameVerifier {
    @Volatile
    var key: Fingerprint? = null
        private set

    override fun verify(hostname: String?, session: SSLSession): Boolean {
        key = (session.peerCertificates.firstOrNull() as? X509Certificate)?.keyFingerprint()
        return key == daemon
    }
}
