package dev.jackpilot.android.net

import dev.jackpilot.core.Fingerprint
import java.security.PrivateKey
import java.security.cert.X509Certificate

/** The key that a Mac knows this phone by, and the self-signed certificate that carries it. */
class PhoneIdentity(val key: PrivateKey, val certificate: X509Certificate) {
    val fingerprint: Fingerprint = certificate.keyFingerprint()
}

internal fun X509Certificate.keyFingerprint(): Fingerprint = Fingerprint.ofKey(publicKey.encoded)
