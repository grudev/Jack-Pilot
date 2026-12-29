package dev.jackpilot.android.push

import android.app.ForegroundServiceStartNotAllowedException
import android.os.Handler
import android.os.Looper
import android.util.Log
import dev.jackpilot.android.service.Connection
import org.unifiedpush.android.connector.FailedReason
import org.unifiedpush.android.connector.PushService
import org.unifiedpush.android.connector.data.PushEndpoint
import org.unifiedpush.android.connector.data.PushMessage

/** Android starts it for a push, also when the app is closed. */
class PushReceiver : PushService() {
    // The connector calls from a thread of its own, or from the main one.
    private val main = Handler(Looper.getMainLooper())

    private val registration get() = Push.registration(applicationContext)

    override fun onNewEndpoint(endpoint: PushEndpoint, instance: String) {
        val subscription = PushSubscription.of(endpoint)
        main.post {
            if (instance == Push.MAC) {
                registration.onAddress(subscription)
                // Until the Mac has the new address, it pushes to the old one.
                if (registration.isOn && !registration.isRegistered) connect()
            } else if (subscription != null) {
                Push.observer?.onSubscription(subscription)
            } else {
                Push.observer?.onFailed(FailedReason.INTERNAL_ERROR)
            }
        }
    }

    override fun onMessage(message: PushMessage, instance: String) {
        if (instance != Push.MAC) return onTest(textOf(message))
        val event = attentionIn(message) ?: return
        main.post {
            // One can still be on its way after push was switched off.
            if (registration.isOn && Connection.showPushed(applicationContext, event)) connect()
        }
    }

    private fun onTest(text: String?) {
        main.post {
            Push.observer?.onMessage(text)
            if (text != null) connect()
        }
    }

    override fun onRegistrationFailed(reason: FailedReason, instance: String) {
        main.post {
            if (instance == Push.MAC) registration.onFailed() else Push.observer?.onFailed(reason)
        }
    }

    override fun onUnregistered(instance: String) {
        main.post {
            when {
                instance != Push.MAC -> Push.observer?.onUnregistered()
                Push.appOn(applicationContext).isThere -> registration.onEnded()
                // The connector says the same of an app that was uninstalled.
                else -> registration.onGone()
            }
        }
    }

    private fun connect() {
        if (!isWorthConnecting(Connection.state)) return
        try {
            Connection.look(applicationContext)
        } catch (e: ForegroundServiceStartNotAllowedException) {
            // Needs a distributor that raises us, or the battery exemption.
            Log.w(TAG, "a push may not start the connection", e)
        }
    }

    private companion object {
        const val TAG = "JackPush"
    }
}
