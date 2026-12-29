package dev.jackpilot.android.service

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.NotificationManager.IMPORTANCE_LOW
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import androidx.annotation.StringRes
import dev.jackpilot.android.MainActivity
import dev.jackpilot.android.R
import dev.jackpilot.core.session.LinkState

/**
 * The permanent one of the connection, and what comes after it. The texts name no session, computer or
 * address, because they can show on the lock screen.
 */
internal class Notifications(private val context: Context) {
    private val manager = context.getSystemService(NotificationManager::class.java)

    init {
        val name = context.getString(R.string.channel_connection)
        manager.createNotificationChannel(NotificationChannel(CONNECTION, name, IMPORTANCE_LOW))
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

    companion object {
        const val CONNECTION_ID = 1
        private const val GIVEN_UP_ID = 3
        private const val CONNECTION = "connection"

        @StringRes
        fun connectionText(state: LinkState): Int = when (state) {
            LinkState.Live -> R.string.notification_connected
            LinkState.NotPaired, LinkState.WrongVersion -> R.string.notification_stopped
            else -> R.string.notification_connecting
        }
    }
}
