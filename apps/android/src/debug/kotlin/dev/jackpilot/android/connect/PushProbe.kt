package dev.jackpilot.android.connect

import android.app.Activity
import android.app.Application
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import dev.jackpilot.android.R
import dev.jackpilot.android.push.Push
import dev.jackpilot.android.push.PushSubscription
import java.io.File
import org.json.JSONObject
import org.unifiedpush.android.connector.FailedReason

/**
 * Shows each push as a notification and notes when it came. It keeps the subscription in the app's
 * private files, in the form that `push_send` reads. Main thread only.
 */
class PushProbe(private val app: Application, private val log: ConnectionLog) : Push.Observer {
    /** What `push_send` takes as its subscription. All of it is secret. */
    var subscription by mutableStateOf<PushSubscription?>(null)
        private set
    var status by mutableStateOf("Not registered")
        private set
    val asJson: String? get() = subscription?.let(::toJson)

    private val file = File(app.filesDir, "push_subscription.json")
    private val notifications = app.getSystemService(NotificationManager::class.java)

    init {
        notifications.createNotificationChannel(
            NotificationChannel(CHANNEL, "Push test", NotificationManager.IMPORTANCE_HIGH),
        )
        if (file.exists()) {
            subscription = fromJson(file.readText())
            status = "Registered earlier"
        }
    }

    fun register(activity: Activity) {
        status = "Waiting for an answer…"
        Push.register(activity) { status = "No app on this phone can receive pushes for us" }
    }

    fun unregister() {
        Push.unregister(app)
        // The connector forgets the registration at once, so no answer comes.
        onUnregistered()
    }

    override fun onSubscription(subscription: PushSubscription) {
        file.writeText(toJson(subscription))
        this.subscription = subscription
        status = "Registered with ${Push.distributor(app)}"
        log.push("registered")
    }

    override fun onFailed(reason: FailedReason) {
        status = "Not registered: $reason"
        log.push("failed reason=$reason")
    }

    override fun onUnregistered() {
        file.delete()
        subscription = null
        status = "Not registered"
        log.push("unregistered")
    }

    override fun onMessage(text: String?) {
        if (text == null) {
            log.push("not_encrypted")
            return
        }
        log.push("received")
        val notification = Notification.Builder(app, CHANNEL)
            .setSmallIcon(R.drawable.ic_notification)
            .setContentTitle("Push test")
            .setContentText(text)
            .setAutoCancel(true)
            .build()
        notifications.notify(NOTIFICATION, notification)
    }

    private companion object {
        const val CHANNEL = "push_test"

        /** The service uses the low numbers. */
        const val NOTIFICATION = 100

        fun toJson(subscription: PushSubscription): String = JSONObject()
            .put("endpoint", subscription.endpoint)
            .put("p256dh", subscription.publicKey)
            .put("auth", subscription.authSecret)
            .toString()

        fun fromJson(text: String): PushSubscription = JSONObject(text).run {
            PushSubscription(getString("endpoint"), getString("p256dh"), getString("auth"))
        }
    }
}
