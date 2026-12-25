package dev.jackpilot.android.net

import java.security.cert.CertificateException
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import okhttp3.tls.HeldCertificate

class PinnedTrustManagerTest {
    private val mac = HeldCertificate.Builder().build().certificate
    private val other = HeldCertificate.Builder().build().certificate
    private val trust = PinnedTrustManager(mac.keyFingerprint())

    @Test
    fun `accepts the pinned key`() {
        trust.checkServerTrusted(arrayOf(mac), "UNKNOWN")
    }

    @Test
    fun `accepts a new certificate for the same key`() {
        val held = HeldCertificate.Builder().build()
        val renewed = HeldCertificate.Builder().keyPair(held.keyPair).commonName("new").build()
        PinnedTrustManager(held.certificate.keyFingerprint())
            .checkServerTrusted(arrayOf(renewed.certificate), "UNKNOWN")
    }

    @Test
    fun `refuses another key`() {
        assertFailsWith<WrongDaemonException> { trust.checkServerTrusted(arrayOf(other), "UNKNOWN") }
    }

    @Test
    fun `only the server's own certificate counts, not the ones it adds`() {
        assertFailsWith<WrongDaemonException> {
            trust.checkServerTrusted(arrayOf(other, mac), "UNKNOWN")
        }
    }

    @Test
    fun `refuses a server without a certificate`() {
        assertFailsWith<CertificateException> { trust.checkServerTrusted(emptyArray(), "UNKNOWN") }
        assertFailsWith<CertificateException> { trust.checkServerTrusted(null, "UNKNOWN") }
    }

    @Test
    fun `trusts nobody else for anything`() {
        assertFailsWith<CertificateException> { trust.checkClientTrusted(arrayOf(mac), "UNKNOWN") }
        assertEquals(0, trust.acceptedIssuers.size)
    }
}
