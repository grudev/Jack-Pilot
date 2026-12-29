package dev.jackpilot.android.notify

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import dev.jackpilot.android.service.Connection

/** Gets the tap on Deny. It isn't exported, so only the app's own notifications reach it. */
class DenyReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        buttonOf(intent)?.let { Connection.deny(context.applicationContext, it) }
    }

    internal companion object {
        private const val SESSION = "session"
        private const val EVENT = "event"

        fun intent(context: Context, button: NoteButton.Deny): Intent =
            Intent(context, DenyReceiver::class.java).put(button)

        /** Also for the way on to the service. */
        fun Intent.put(button: NoteButton.Deny): Intent =
            putExtra(SESSION, button.session).putExtra(EVENT, button.event)

        fun buttonOf(intent: Intent): NoteButton.Deny? {
            val session = intent.getStringExtra(SESSION) ?: return null
            if (!intent.hasExtra(EVENT)) return null
            return NoteButton.Deny(session, intent.getLongExtra(EVENT, 0))
        }
    }
}
