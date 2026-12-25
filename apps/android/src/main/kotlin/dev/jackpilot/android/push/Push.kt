package dev.jackpilot.android.push

import android.app.Activity
import android.content.Context
import dev.jackpilot.core.session.LinkState
import org.unifiedpush.android.connector.FailedReason
import org.unifiedpush.android.connector.UnifiedPush
import org.unifiedpush.android.connector.data.PushEndpoint
import org.unifiedpush.android.connector.data.PushMessage

/**
 * Pushes from our own server, which another app on the phone (the distributor) receives for us.
 * A push is only a hint to connect: what it says never decides anything. Main thread only.
 */
object Push {
    /** Hears everything, also when no screen is open. */
    interface Observer {
        fun onSubscription(subscription: PushSubscription)
        fun onFailed(reason: FailedReason)
        fun onUnregistered()

        /** Without a [text], it was not encrypted for this phone: anyone can have sent it. */
        fun onMessage(text: String?)
    }

    var observer: Observer? = null

    /** The [observer] gets the answer. [onNoDistributor] is called if no app can receive for us. */
    fun register(activity: Activity, onNoDistributor: () -> Unit) {
        UnifiedPush.tryUseCurrentOrDefaultDistributor(activity) { found ->
            if (found) UnifiedPush.register(activity.applicationContext) else onNoDistributor()
        }
    }

    fun unregister(context: Context) = UnifiedPush.unregister(context)

    /** The app that receives for us, once it has given us an endpoint. */
    fun distributor(context: Context): String? = UnifiedPush.getAckDistributor(context)
}

/** What the Mac needs to push to this phone. All of it is secret. */
class PushSubscription(val endpoint: String, val publicKey: String, val authSecret: String) {
    internal companion object {
        /** Null without keys: a push that can't be encrypted is not wanted. */
        fun of(endpoint: PushEndpoint): PushSubscription? =
            endpoint.pubKeySet?.let { PushSubscription(endpoint.url, it.pubKey, it.auth) }
    }
}

/** Null if the message was not encrypted for this phone. */
internal fun textOf(message: PushMessage): String? =
    if (message.decrypted) message.content.decodeToString() else null

/** Leaves a living connection alone, and a refusal too: a push doesn't change the Mac's mind. */
internal fun isWorthConnecting(state: LinkState): Boolean = when (state) {
    is LinkState.Offline -> true
    is LinkState.Reconnecting -> state.retryIn != null
    LinkState.Connecting, LinkState.Live, LinkState.NotPaired, LinkState.WrongVersion -> false
}
