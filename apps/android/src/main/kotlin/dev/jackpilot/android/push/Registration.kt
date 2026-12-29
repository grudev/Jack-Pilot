package dev.jackpilot.android.push

import android.content.SharedPreferences
import androidx.annotation.StringRes
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.core.content.edit
import dev.jackpilot.android.R
import dev.jackpilot.android.service.Answer
import dev.jackpilot.core.Fingerprint
import dev.jackpilot.core.wire.ControlOp
import dev.jackpilot.core.wire.ControlResult
import dev.jackpilot.core.wire.ErrorCode
import dev.jackpilot.core.wire.PushInfo
import java.net.URI
import java.net.URISyntaxException

/** Why there is no push, although the person wanted it. */
internal enum class PushProblem(@StringRes val text: Int) {
    /** The address was on another server than the Mac's. */
    OtherServer(R.string.push_other_server),

    /** The Mac didn't want the address. */
    Refused(R.string.push_refused),

    /** No app can receive for us. */
    NoApp(R.string.push_no_app),

    /** The app that receives for us could not get an address. */
    Failed(R.string.push_failed),

    /** That app has ended it. */
    Ended(R.string.push_ended),

    /** That app is not on this phone any more. Push stays on until the person switches it off. */
    Gone(R.string.push_gone),
}

/**
 * Whether the Mac may push to this phone, and all that follows from it: an address from the app that
 * receives for us goes to the Mac, and only if it is on the Mac's own server.
 *
 * The address is secret, and it is never stored here. If one is lost with the process, the app that
 * receives for us says it again. Main thread only.
 */
internal class Registration(private val preferences: SharedPreferences, private val host: Host) {
    interface Host {
        /** Asks for an address, which comes to [onAddress]. False if no app can receive for us. */
        fun register(): Boolean

        /** Gives the address back. No answer comes. */
        fun unregister()

        /** [onAnswer] is called once, on the main thread. */
        fun request(op: ControlOp, onAnswer: (Answer) -> Unit)
    }

    private var mac: Fingerprint? = null

    /** The person has said yes. */
    var isOn by mutableStateOf(false)
        private set

    /** The push server of the Mac, as it said last. Null if it has none, or if nobody knows yet. */
    var server by mutableStateOf<String?>(null)
        private set

    /** The Mac has the newest address of this phone. False from the moment another one is asked for. */
    var isRegistered by mutableStateOf(false)
        private set

    var problem by mutableStateOf<PushProblem?>(null)
        private set

    private var isLive = false

    /** The Mac may not have the newest address. */
    private var isDue = false

    /** The newest address, until the Mac has it. */
    private var address: PushSubscription? = null

    init {
        // Reading one by one throws if a value has another type.
        val saved = preferences.all
        mac = (saved[MAC] as? String)?.let(Fingerprint::parse)
        if (mac != null) {
            isOn = saved[ON] == true
            isDue = saved[DUE] == true
            problem = PushProblem.entries.firstOrNull { it.name == saved[PROBLEM] }
        }
    }

    /** What was agreed with another Mac is over. */
    fun belongTo(mac: Fingerprint) {
        if (this.mac == mac) return
        if (this.mac != null) forget()
        this.mac = mac
    }

    /** The Mac is not to be known any more. Call it while there still is a connection. */
    fun forget() {
        if (isOn) end(null)
        mac = null
        server = null
        isRegistered = false
        problem = null
        isLive = false
        store()
    }

    // The connection.

    /** There is a new connection, and this is what the Mac says about push. */
    fun onReady(push: PushInfo?) {
        isLive = true
        server = push?.server
        // What the Mac has can be an older one.
        isRegistered = push?.registered == true && !isDue
        when {
            push == null -> Unit
            // It was switched off without a connection.
            !isOn -> if (push.registered) takeBack()
            address != null -> send()
            // Nobody has tapped anything here, so it doesn't end.
            isDue || !push.registered -> if (!ask()) onGone()
        }
    }

    fun offline() {
        isLive = false
    }

    // The person.

    /** Also to try again. Does nothing without a connection to a Mac that has a push server. */
    fun switchOn() {
        if (!isLive || server == null) return
        isOn = true
        problem = null
        if (!ask()) end(PushProblem.NoApp)
    }

    fun switchOff() = end(null)

    /** There was no app to switch it on with. Trying again in vain doesn't switch it off. */
    fun noApp() {
        if (!isOn) end(PushProblem.NoApp)
    }

    // The app that receives for us.

    /** The first address, or another one. Null if it came without keys. */
    fun onAddress(new: PushSubscription?) {
        when {
            // It was on its way when push was switched off.
            !isOn -> host.unregister()
            new == null -> onFailed()
            else -> {
                address = new
                isDue = true
                isRegistered = false
                store()
                send()
            }
        }
    }

    /** It is tried again with the next connection. */
    fun onFailed() {
        if (!isOn) return
        problem = PushProblem.Failed
        store()
    }

    fun onEnded() {
        if (isOn) end(PushProblem.Ended)
    }

    /** The Mac keeps the address, where nobody receives now, until the person decides. */
    fun onGone() {
        if (!isOn) return
        problem = PushProblem.Gone
        store()
    }

    /** False if no app can receive for us. */
    private fun ask(): Boolean {
        isDue = true
        isRegistered = false
        store()
        return host.register()
    }

    private fun send() {
        val new = address ?: return
        val server = server ?: return
        if (!isOnServer(new.endpoint, server)) return end(PushProblem.OtherServer)
        // Otherwise it goes out with the next connection.
        if (!isLive) return
        host.request(ControlOp.RegisterPush(new.endpoint, new.publicKey, new.authSecret)) { answer ->
            // Switched off meanwhile, or there is a newer one.
            if (address !== new) return@request
            val result = (answer as? Answer.Result)?.result
            if (result == ControlResult.PushRegistered) {
                address = null
                isDue = false
                isRegistered = true
                problem = null
                store()
            } else if ((result as? ControlResult.Error)?.code == ErrorCode.BAD_ENDPOINT) {
                end(PushProblem.Refused)
            }
        }
    }

    /** Off, until the person switches it on again. */
    private fun end(why: PushProblem?) {
        isOn = false
        isDue = false
        address = null
        problem = why
        store()
        host.unregister()
        takeBack()
    }

    /** Without a connection, the next one brings [onReady], and it is done then. */
    private fun takeBack() {
        if (!isLive || server == null) return
        host.request(ControlOp.UnregisterPush) { answer ->
            val result = (answer as? Answer.Result)?.result
            if (!isOn && result == ControlResult.PushUnregistered) isRegistered = false
        }
    }

    private fun store() = preferences.edit(commit = true) {
        clear()
        val mac = mac ?: return@edit
        putString(MAC, mac.toString())
        putBoolean(ON, isOn)
        putBoolean(DUE, isDue)
        problem?.let { putString(PROBLEM, it.name) }
    }

    private companion object {
        const val MAC = "mac"
        const val ON = "on"
        const val DUE = "due"
        const val PROBLEM = "problem"
    }
}

/** Whether scheme, host and port are the same. False for everything that can't be read. */
internal fun isOnServer(endpoint: String, server: String): Boolean {
    val ours = originOf(server) ?: return false
    return originOf(endpoint) == ours
}

private fun originOf(url: String): Triple<String, String, Int>? {
    val uri = try {
        URI(url)
    } catch (_: URISyntaxException) {
        // Its text has the address in it.
        return null
    }
    val scheme = uri.scheme?.lowercase()
    val usual = when (scheme) {
        "https" -> 443
        "http" -> 80
        else -> return null
    }
    val host = uri.host?.lowercase()
    if (host == null || uri.rawUserInfo != null) return null
    return Triple(scheme, host, if (uri.port == -1) usual else uri.port)
}
