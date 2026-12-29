package dev.jackpilot.android.push

import android.app.Activity
import android.content.Context
import android.os.PowerManager
import dev.jackpilot.android.service.Answer
import dev.jackpilot.android.service.Connection
import dev.jackpilot.core.session.LinkState
import dev.jackpilot.core.wire.ControlEvent
import dev.jackpilot.core.wire.ControlMessage
import dev.jackpilot.core.wire.ControlOp
import dev.jackpilot.core.wire.Incoming
import dev.jackpilot.core.wire.WireException
import org.unifiedpush.android.connector.FailedReason
import org.unifiedpush.android.connector.UnifiedPush
import org.unifiedpush.android.connector.data.PushEndpoint
import org.unifiedpush.android.connector.data.PushMessage

/**
 * Pushes from our own server, which another app on the phone (the distributor) receives for us.
 * A push is only a hint to connect: what it says never decides anything. Main thread only.
 */
object Push {
    /** Hears what comes for the test registration of a debug build, and nothing of the Mac's. */
    interface Observer {
        fun onSubscription(subscription: PushSubscription)
        fun onFailed(reason: FailedReason)
        fun onUnregistered()

        /** Without a [text], it was not encrypted for this phone: anyone can have sent it. */
        fun onMessage(text: String?)
    }

    var observer: Observer? = null

    /** The name of our registration for the Mac at the connector. The test has the usual one. */
    internal const val MAC = "mac"

    private var registration: Registration? = null

    /** One for the whole process: its screen, the service and the receiver change the same one. */
    internal fun registration(context: Context): Registration =
        registration ?: Registration(
            context.getSharedPreferences("push", Context.MODE_PRIVATE),
            AtConnector(context.applicationContext),
        ).also { registration = it }

    /** The [observer] gets the answer. [onNoDistributor] is called if no app can receive for us. */
    fun register(activity: Activity, onNoDistributor: () -> Unit) = choose(activity) { found ->
        if (found) UnifiedPush.register(activity.applicationContext) else onNoDistributor()
    }

    fun unregister(context: Context) = UnifiedPush.unregister(context)

    /** Settles which app receives for us. If there are several, Android asks the user. */
    internal fun choose(activity: Activity, onChosen: (Boolean) -> Unit) =
        UnifiedPush.tryUseCurrentOrDefaultDistributor(activity, onChosen)

    /** The app that receives for us, once it has given us an endpoint. */
    fun distributor(context: Context): String? = UnifiedPush.getAckDistributor(context)

    /** What Android says about the app that receives for us, or would. */
    internal fun appOn(context: Context): PushApp {
        val app = UnifiedPush.getSavedDistributor(context)
            ?: UnifiedPush.getDistributors(context).let { it.singleOrNull() ?: return PushApp(it.isNotEmpty()) }
        val power = context.getSystemService(PowerManager::class.java)
        return PushApp(isThere = true, mayRunFreely = power.isIgnoringBatteryOptimizations(app))
    }

    private class AtConnector(private val app: Context) : Registration.Host {
        override fun register(): Boolean {
            if (UnifiedPush.getSavedDistributor(app) == null) return false
            UnifiedPush.register(app, MAC)
            return true
        }

        override fun unregister() = UnifiedPush.unregister(app, MAC)

        override fun request(op: ControlOp, onAnswer: (Answer) -> Unit) =
            Connection.request(op, onAnswer)
    }
}

/** @property mayRunFreely false also if nobody knows which one of several it will be */
internal data class PushApp(val isThere: Boolean, val mayRunFreely: Boolean = false)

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

/** No push is longer than this, and nobody has to read one that is. */
private const val LONGEST = 4096

/**
 * The event that the Mac has sent by push. Null for everything else: what was not encrypted for this
 * phone, is too long, or is another message of the Mac's, which only a connection may bring.
 */
internal fun attentionIn(message: PushMessage): ControlEvent.Attention? {
    if (message.content.size > LONGEST) return null
    val text = textOf(message) ?: return null
    return try {
        (ControlMessage.decode(text) as? Incoming.Known)?.message as? ControlEvent.Attention
    } catch (_: WireException) {
        null
    }
}

/** Leaves a living connection alone, and a refusal too: a push doesn't change the Mac's mind. */
internal fun isWorthConnecting(state: LinkState): Boolean = when (state) {
    is LinkState.Offline -> true
    is LinkState.Reconnecting -> state.retryIn != null
    LinkState.Connecting, LinkState.Live, LinkState.NotPaired, LinkState.WrongVersion -> false
}
