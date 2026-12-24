package dev.jackpilot.android.net

import java.net.Socket
import java.security.Principal
import java.security.PrivateKey
import java.security.cert.X509Certificate
import javax.net.ssl.SSLEngine
import javax.net.ssl.X509ExtendedKeyManager

/** Offers this phone's certificate to the server, and has nothing else to offer. */
internal class PhoneKeyManager(private val identity: PhoneIdentity) : X509ExtendedKeyManager() {
    override fun chooseClientAlias(
        keyTypes: Array<out String>?,
        issuers: Array<out Principal>?,
        socket: Socket?,
    ): String? = alias(keyTypes)

    override fun chooseEngineClientAlias(
        keyTypes: Array<out String>?,
        issuers: Array<out Principal>?,
        engine: SSLEngine?,
    ): String? = alias(keyTypes)

    override fun getClientAliases(
        keyType: String?,
        issuers: Array<out Principal>?,
    ): Array<String>? = alias(arrayOf(keyType))?.let { arrayOf(it) }

    override fun getCertificateChain(alias: String?): Array<X509Certificate>? =
        if (alias == ALIAS) arrayOf(identity.certificate) else null

    override fun getPrivateKey(alias: String?): PrivateKey? =
        if (alias == ALIAS) identity.key else null

    // The phone is never a TLS server.
    override fun chooseServerAlias(
        keyType: String?,
        issuers: Array<out Principal>?,
        socket: Socket?,
    ): String? = null

    override fun getServerAliases(
        keyType: String?,
        issuers: Array<out Principal>?,
    ): Array<String>? = null

    // Issuers don't matter: the certificate is self-signed, and the Mac looks only at the key.
    private fun alias(keyTypes: Array<out String?>?): String? =
        ALIAS.takeIf { keyTypes?.contains(identity.key.algorithm) == true }

    private companion object {
        const val ALIAS = "phone"
    }
}
