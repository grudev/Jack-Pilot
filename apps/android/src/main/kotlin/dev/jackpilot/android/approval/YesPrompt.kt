package dev.jackpilot.android.approval

import android.app.KeyguardManager
import android.content.Context
import android.hardware.biometrics.BiometricManager
import android.hardware.biometrics.BiometricManager.Authenticators
import android.hardware.biometrics.BiometricPrompt
import android.os.CancellationSignal
import androidx.annotation.StringRes
import dev.jackpilot.android.R

/** How the person proves who they are. One of these alone, never the choice between both. */
internal enum class YesLock {
    /** A fingerprint, or another biometric that Android counts as class 3. */
    Biometric,
    ScreenLock,
}

/** Whether this phone can ask now, and with what. */
internal sealed interface LockChoice {
    data class Ask(val lock: YesLock) : LockChoice

    /** No yes from this phone now. */
    data class No(@StringRes val why: Int) : LockChoice
}

/**
 * The screen lock takes the place of a class 3 biometric only where there is none: neither while
 * the sensor is busy, nor when Android doesn't trust it.
 *
 * @param biometrics what [BiometricManager.canAuthenticate] says about class 3
 */
internal fun chooseLock(biometrics: Int, hasScreenLock: Boolean): LockChoice = when (biometrics) {
    BiometricManager.BIOMETRIC_SUCCESS -> LockChoice.Ask(YesLock.Biometric)
    BiometricManager.BIOMETRIC_ERROR_NONE_ENROLLED,
    BiometricManager.BIOMETRIC_ERROR_NO_HARDWARE,
    -> if (hasScreenLock) {
        LockChoice.Ask(YesLock.ScreenLock)
    } else {
        LockChoice.No(R.string.approval_no_screen_lock)
    }
    BiometricManager.BIOMETRIC_ERROR_HW_UNAVAILABLE ->
        LockChoice.No(R.string.approval_sensor_busy)
    BiometricManager.BIOMETRIC_ERROR_SECURITY_UPDATE_REQUIRED ->
        LockChoice.No(R.string.approval_update_needed)
    else -> LockChoice.No(R.string.approval_cannot_check)
}

/** How one question of Android's went, as far as it has got. */
internal sealed interface YesStep {
    /** The person has proven who they are. */
    data object Succeeded : YesStep

    /** A finger that is not known. Android goes on asking. */
    data object Failed : YesStep

    data object Cancelled : YesStep
    data object LockedOut : YesStep

    /** @property message Android's own words */
    data class Broken(val message: String) : YesStep
}

/** @param code one of the errors of [BiometricPrompt], which all end the question */
internal fun stepFor(code: Int, message: String): YesStep = when (code) {
    BiometricPrompt.BIOMETRIC_ERROR_CANCELED,
    BiometricPrompt.BIOMETRIC_ERROR_USER_CANCELED,
    -> YesStep.Cancelled
    BiometricPrompt.BIOMETRIC_ERROR_LOCKOUT,
    BiometricPrompt.BIOMETRIC_ERROR_LOCKOUT_PERMANENT,
    -> YesStep.LockedOut
    else -> YesStep.Broken(message)
}

/** What Android's question says. [tool] and [start] are safe to show. */
internal data class YesQuestion(@StringRes val title: Int, val tool: String, val start: String)

/** Android's question before a yes. */
internal interface YesPrompt {
    /** See [chooseLock]. */
    val biometrics: Int
    val hasScreenLock: Boolean

    /**
     * Asks the person. [onStep] hears what becomes of this question and of no other. The returned
     * function takes the question back.
     */
    fun ask(question: YesQuestion, lock: YesLock, onStep: (YesStep) -> Unit): () -> Unit
}

/** @param context that of the activity, so that the question belongs to the screen */
internal class AndroidYesPrompt(private val context: Context) : YesPrompt {
    override val biometrics: Int
        get() = context.getSystemService(BiometricManager::class.java)
            .canAuthenticate(Authenticators.BIOMETRIC_STRONG)

    override val hasScreenLock: Boolean
        get() = context.getSystemService(KeyguardManager::class.java).isDeviceSecure

    override fun ask(
        question: YesQuestion,
        lock: YesLock,
        onStep: (YesStep) -> Unit,
    ): () -> Unit {
        val cancel = CancellationSignal()
        val builder = BiometricPrompt.Builder(context)
            .setTitle(context.getString(question.title))
            .setSubtitle(question.tool)
            .setDescription(question.start)
            // A face alone, seen by chance, is no yes.
            .setConfirmationRequired(true)
        when (lock) {
            YesLock.Biometric -> builder
                .setAllowedAuthenticators(Authenticators.BIOMETRIC_STRONG)
                // Android wants this button here, and calls nothing else after it.
                .setNegativeButton(
                    context.getString(R.string.approval_cancel),
                    context.mainExecutor,
                ) { _, _ -> onStep(YesStep.Cancelled) }
            YesLock.ScreenLock ->
                builder.setAllowedAuthenticators(Authenticators.DEVICE_CREDENTIAL)
        }
        builder.build().authenticate(
            cancel,
            context.mainExecutor,
            object : BiometricPrompt.AuthenticationCallback() {
                override fun onAuthenticationSucceeded(
                    result: BiometricPrompt.AuthenticationResult,
                ) = onStep(YesStep.Succeeded)

                override fun onAuthenticationFailed() = onStep(YesStep.Failed)

                // Android has no words for some of them.
                override fun onAuthenticationError(code: Int, text: CharSequence?) =
                    onStep(stepFor(code, text?.toString() ?: "$code"))
            },
        )
        return cancel::cancel
    }
}
