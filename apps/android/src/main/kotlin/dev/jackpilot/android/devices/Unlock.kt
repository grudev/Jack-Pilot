package dev.jackpilot.android.devices

import android.app.KeyguardManager
import android.content.Context
import android.hardware.biometrics.BiometricManager.Authenticators
import android.hardware.biometrics.BiometricPrompt
import android.os.CancellationSignal
import dev.jackpilot.android.R

/** How one question to the user went, as far as it has got. */
internal enum class UnlockStep {
    /** The user has proven who they are. */
    Succeeded,

    /** A finger that is not known. Android goes on asking. */
    Failed,

    /** Cancelled, locked out or anything else that ends the question. */
    Ended,
}

/** Android's question for a fingerprint or the screen lock. */
internal interface Unlock {
    val hasScreenLock: Boolean

    /**
     * Asks the user before [device] is removed. [onStep] hears what becomes of this question and of
     * no other. The returned function takes the question back.
     */
    fun ask(device: DeviceRow, onStep: (UnlockStep) -> Unit): () -> Unit
}

/** @param context that of the activity, so that the question belongs to the screen */
internal class AndroidUnlock(private val context: Context) : Unlock {
    override val hasScreenLock: Boolean
        get() = context.getSystemService(KeyguardManager::class.java).isDeviceSecure

    override fun ask(device: DeviceRow, onStep: (UnlockStep) -> Unit): () -> Unit {
        val cancel = CancellationSignal()
        BiometricPrompt.Builder(context)
            .setTitle(context.getString(R.string.devices_unlock_title, device.name))
            // Two devices can have the same name.
            .setSubtitle(device.short)
            // With the screen lock, also for a phone without an enrolled finger.
            .setAllowedAuthenticators(
                Authenticators.BIOMETRIC_STRONG or Authenticators.DEVICE_CREDENTIAL,
            )
            .build()
            .authenticate(
                cancel,
                context.mainExecutor,
                object : BiometricPrompt.AuthenticationCallback() {
                    override fun onAuthenticationSucceeded(
                        result: BiometricPrompt.AuthenticationResult,
                    ) = onStep(UnlockStep.Succeeded)

                    override fun onAuthenticationFailed() = onStep(UnlockStep.Failed)

                    override fun onAuthenticationError(code: Int, text: CharSequence) =
                        onStep(UnlockStep.Ended)
                },
            )
        return cancel::cancel
    }
}
