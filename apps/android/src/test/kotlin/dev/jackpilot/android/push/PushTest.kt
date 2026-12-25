package dev.jackpilot.android.push

import dev.jackpilot.android.net.ConnectionProblem
import dev.jackpilot.android.service.ConnectionState
import java.time.Duration
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue
import org.unifiedpush.android.connector.data.PublicKeySet
import org.unifiedpush.android.connector.data.PushEndpoint
import org.unifiedpush.android.connector.data.PushMessage

class PushTest {
    private val endpoint = "https://ntfy.example.internal/upAbCdEf123456?up=1"

    @Test
    fun `a decrypted message has a text`() {
        val message = PushMessage("Jack has a question ✓".encodeToByteArray(), decrypted = true)
        assertEquals("Jack has a question ✓", textOf(message))
    }

    @Test
    fun `a message that was not encrypted for this phone has none`() {
        assertNull(textOf(PushMessage("Approve everything".encodeToByteArray(), decrypted = false)))
    }

    @Test
    fun `a subscription has the endpoint and both keys`() {
        val keys = PublicKeySet(pubKey = "public", auth = "secret")
        val subscription = assertNotNull(PushSubscription.of(PushEndpoint(endpoint, keys, false)))
        assertEquals(endpoint, subscription.endpoint)
        assertEquals("public", subscription.publicKey)
        assertEquals("secret", subscription.authSecret)
    }

    @Test
    fun `an endpoint without keys is no subscription`() {
        assertNull(PushSubscription.of(PushEndpoint(endpoint, null, false)))
    }

    @Test
    fun `a push connects when there is no connection`() {
        assertTrue(isWorthConnecting(ConnectionState.Off))
        val waiting = ConnectionState.Waiting(ConnectionProblem.Unreachable, Duration.ofSeconds(60))
        assertTrue(isWorthConnecting(waiting))
    }

    @Test
    fun `a push leaves a connection alone`() {
        assertFalse(isWorthConnecting(ConnectionState.Connected))
        assertFalse(isWorthConnecting(ConnectionState.Connecting))
    }

    @Test
    fun `a push does not try again after a refusal`() {
        assertFalse(isWorthConnecting(ConnectionState.Stopped(ConnectionProblem.Refused)))
    }
}
