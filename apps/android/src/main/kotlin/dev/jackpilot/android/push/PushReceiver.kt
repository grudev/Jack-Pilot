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

    override fun onNewEndpoint(endpoint: PushEndpoint, instance: String) {
        val subscription = PushSubscription.of(endpoint)
        main.post {
            if (subscription != null) {
                Push.observer?.onSubscription(subscription)
            } else {
                Push.observer?.onFailed(FailedReason.INTERNAL_ERROR)
            }
        }
    }

    override fun onMessage(message: PushMessage, instance: String) {
        val text = textOf(message)
        main.post {
            Push.observer?.onMessage(text)
            if (text != null && isWorthConnecting(Connection.state)) connect()
        }
    }

    override fun onRegistrationFailed(reason: FailedReason, instance: String) {
        main.post { Push.observer?.onFailed(reason) }
    }

    override fun onUnregistered(instance: String) {
        main.post { Push.observer?.onUnregistered() }
    }

    private fun connect() {
        try {
            Connection.resume(applicationContext)
        } catch (e: ForegroundServiceStartNotAllowedException) {
            // Needs a distributor that raises us, or the battery exemption.
            Log.w(TAG, "a push may not start the connection", e)
        }
    }

    private companion object {
        const val TAG = "JackPush"
    }
}
