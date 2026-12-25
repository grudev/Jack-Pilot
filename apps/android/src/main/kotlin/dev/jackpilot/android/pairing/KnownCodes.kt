package dev.jackpilot.android.pairing

import dev.jackpilot.core.PairingCode
import java.security.MessageDigest
import java.time.Duration

/**
 * What this app knows by itself about the codes that it has read. In memory only, and only a hash of
 * each secret.
 *
 * @param clock the time since some moment in the past, sleep included
 */
internal class KnownCodes(private val clock: () -> Duration) {
    private val known = mutableMapOf<String, Known>()

    /** The same one for each time that the same code is read. */
    fun read(code: PairingCode): Known {
        val hash = MessageDigest.getInstance("SHA-256").digest(code.secret).toHexString()
        return known.getOrPut(hash) { Known(readAt = clock()) }
    }

    inner class Known(private val readAt: Duration) {
        /** Set it when the Mac has accepted the code. That burns it, whatever the answer is. */
        var isUsed = false

        /** Null if the code may still work. The Mac has made it some time before it was read. */
        val problem: PairingProblem?
            get() = when {
                isUsed -> PairingProblem.Used
                clock() - readAt >= LIFETIME -> PairingProblem.Expired
                else -> null
            }
    }

    private companion object {
        /** The same as on the Mac. */
        val LIFETIME: Duration = Duration.ofMinutes(5)
    }
}
