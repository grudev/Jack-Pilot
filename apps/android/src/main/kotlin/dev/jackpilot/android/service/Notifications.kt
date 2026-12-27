package dev.jackpilot.android.service

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.NotificationManager.IMPORTANCE_HIGH
import android.app.NotificationManager.IMPORTANCE_LOW
import android.app.NotificationManager.IMPORTANCE_NONE
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import androidx.annotation.StringRes
import dev.jackpilot.android.MainActivity
import dev.jackpilot.android.R
import dev.jackpilot.core.session.LinkState

/** The texts name no session, computer or address, because they can show on the lock screen. */
internal class Notifications(private val context: Context) {
    private val manager = context.getSystemService(NotificationManager::class.java)

    init {
        manager.createNotificationChannels(
            listOf(
                channel(CONNECTION, R.string.channel_connection, IMPORTANCE_LOW),
                channel(EVENTS, R.string.channel_events, IMPORTANCE_HIGH),
            ),
        )
    }

    fun connection(state: LinkState): Notification =
        builder(CONNECTION, connectionText(state))
            .setOngoing(true)
            .setOnlyAlertOnce(true)
            .setForegroundServiceBehavior(Notification.FOREGROUND_SERVICE_IMMEDIATE)
            .build()

    fun showConnection(state: LinkState) =
        manager.notify(CONNECTION_ID, connection(state))

    /** Stays after the service has ended, so that the silence is not taken for an end. */
    fun showGivenUp() {
        val text = context.getString(R.string.notification_given_up)
        val note = builder(CONNECTION, R.string.notification_stopped)
            .setContentText(text)
            .setStyle(Notification.BigTextStyle().bigText(text))
            .setAutoCancel(true)
            .build()
        manager.notify(GIVEN_UP_ID, note)
    }

    /** There is a connection again, or a new try. */
    fun hideGivenUp() = manager.cancel(GIVEN_UP_ID)

    /** False if the user has turned these notifications off. */
    fun showEvent(): Boolean {
        val allowed = manager.areNotificationsEnabled() &&
            manager.getNotificationChannel(EVENTS).importance != IMPORTANCE_NONE
        if (allowed) {
            val event = builder(EVENTS, R.string.notification_event).setAutoCancel(true).build()
            manager.notify(EVENT_ID, event)
        }
        return allowed
    }

    private fun builder(channel: String, @StringRes text: Int): Notification.Builder {
        val open = PendingIntent.getActivity(
            context,
            0,
            Intent(context, MainActivity::class.java),
            PendingIntent.FLAG_IMMUTABLE,
        )
        return Notification.Builder(context, channel)
            .setSmallIcon(R.drawable.ic_notification)
            .setContentTitle(context.getString(text))
            .setContentIntent(open)
    }

    private fun channel(id: String, @StringRes name: Int, importance: Int) =
        NotificationChannel(id, context.getString(name), importance)

    companion object {
        const val CONNECTION_ID = 1
        private const val EVENT_ID = 2
        private const val GIVEN_UP_ID = 3
        private const val CONNECTION = "connection"
        private const val EVENTS = "events"

        @StringRes
        fun connectionText(state: LinkState): Int = when (state) {
            LinkState.Live -> R.string.notification_connected
            LinkState.NotPaired, LinkState.WrongVersion -> R.string.notification_stopped
            else -> R.string.notification_connecting
        }
    }
}
