package dev.jackpilot.android.pairing

import androidx.annotation.StringRes
import dev.jackpilot.android.R
import dev.jackpilot.core.Fingerprint

/** What the screen shows. The secret of the code is never part of it. */
sealed interface PairingState {
    /** @property problem why the last try has ended, or null */
    data class Start(val problem: PairingProblem? = null) : PairingState

    /** The camera looks for a code. [isForeign] if it has seen one that is not from Jack Pilot. */
    data class Scan(val isForeign: Boolean = false) : PairingState

    /**
     * Nothing but a TLS handshake has happened so far. With another key it ends here.
     *
     * @property macName from the code, so it proves nothing
     * @property inCode the key that the Mac must have
     * @property onNetwork the key of whoever answers, or null until somebody does
     * @property isReady whether the user can go on now. Never with two different keys.
     */
    data class Check(
        val macName: String,
        val inCode: Fingerprint,
        val onNetwork: Fingerprint? = null,
        val isReady: Boolean = false,
    ) : PairingState {
        val isStranger: Boolean get() = onNetwork != null && onNetwork != inCode
    }

    /** The Mac asks its user about this phone. */
    data class Confirm(val phone: Fingerprint) : PairingState

    data class Paired(val macName: String) : PairingState

    /** The Mac has taken this phone off its list. */
    data object Removed : PairingState
}

/**
 * Why there is no pairing. The daemon gives one answer to a wrong, a used and an expired code, so the
 * app only says more where it knows more by itself.
 */
enum class PairingProblem(@StringRes val text: Int) {
    NotACode(R.string.pairing_not_a_code),
    OtherVersion(R.string.pairing_other_version),
    Damaged(R.string.pairing_damaged),
    NoPrivateAddress(R.string.pairing_no_private_address),

    /** The app has read this code too long ago. */
    Expired(R.string.pairing_expired),

    /** The Mac has taken this code from this phone before. */
    Used(R.string.pairing_used),

    /** The Mac is there, but this code does not work. It doesn't say why. */
    NotAccepted(R.string.pairing_not_accepted),

    /** The Mac has asked its user, and the answer was no, or there was none. */
    Refused(R.string.pairing_refused),

    /** The code has reached the Mac, and nobody knows what became of it. */
    NoAnswer(R.string.pairing_no_answer),
    Unreachable(R.string.pairing_unreachable),
    NoKey(R.string.pairing_no_key),
    CameraRefused(R.string.pairing_camera_refused),
    CameraFailed(R.string.pairing_camera_failed),
}
