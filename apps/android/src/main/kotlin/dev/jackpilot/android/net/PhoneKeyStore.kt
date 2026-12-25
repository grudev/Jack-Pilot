package dev.jackpilot.android.net

import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyInfo
import android.security.keystore.KeyProperties
import java.security.KeyFactory
import java.security.KeyPairGenerator
import java.security.KeyStore
import java.security.PrivateKey
import java.security.cert.X509Certificate
import java.security.spec.ECGenParameterSpec
import javax.security.auth.x500.X500Principal

/** Keeps this phone's key in the Android Keystore. The key itself can never be read out. */
object PhoneKeyStore {
    private const val PROVIDER = "AndroidKeyStore"
    private const val ALIAS = "phone"

    /**
     * Creates the key on first use. It can take a while, so call it off the main thread.
     *
     * Throws if there is a key that cannot be used. A new one in its place would be a new phone to
     * every Mac, so that must not happen silently.
     */
    @Synchronized
    fun loadOrCreate(): PhoneIdentity {
        val store = KeyStore.getInstance(PROVIDER).apply { load(null) }
        if (!store.containsAlias(ALIAS)) create()
        return PhoneIdentity(
            key = store.getKey(ALIAS, null) as PrivateKey,
            certificate = store.getCertificate(ALIAS) as X509Certificate,
        )
    }

    /** Where the key is kept: one of the `SECURITY_LEVEL_` values in [KeyProperties]. */
    fun securityLevel(identity: PhoneIdentity): Int =
        KeyFactory.getInstance(identity.key.algorithm, PROVIDER)
            .getKeySpec(identity.key, KeyInfo::class.java)
            .securityLevel

    private fun create() {
        val spec = KeyGenParameterSpec.Builder(ALIAS, KeyProperties.PURPOSE_SIGN)
            .setAlgorithmParameterSpec(ECGenParameterSpec("secp256r1"))
            // Android's TLS code computes the digest itself and has the key sign the result.
            .setDigests(KeyProperties.DIGEST_SHA256, KeyProperties.DIGEST_NONE)
            // Every Mac and everyone who asks the phone for its certificate can read this name.
            .setCertificateSubject(X500Principal("CN=jack-pilot"))
            .build()
        KeyPairGenerator.getInstance(KeyProperties.KEY_ALGORITHM_EC, PROVIDER)
            .apply { initialize(spec) }
            .generateKeyPair()
    }
}
