package dev.jackpilot.android.notify

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import dev.jackpilot.android.MainActivity
import dev.jackpilot.android.R
import dev.jackpilot.android.approval.Word
import dev.jackpilot.core.wire.WirePath

/** Shows a [Note] as it is, and adds nothing to it. */
internal class AndroidTray(private val context: Context) : Tray {
    private val manager = context.getSystemService(NotificationManager::class.java)

    init {
        manager.createNotificationChannels(
            NoteChannel.entries.map {
                NotificationChannel(it.id, context.getString(it.label), it.importance).apply {
                    if (!it.hasSound) setSound(null, null)
                }
            },
        )
        // From before the kinds had channels of their own.
        manager.deleteNotificationChannel("events")
    }

    override fun show(note: Note): Boolean {
        val isAllowed = manager.areNotificationsEnabled() &&
            manager.getNotificationChannel(note.channel.id)?.importance !=
            NotificationManager.IMPORTANCE_NONE
        if (isAllowed) manager.notify(note.tag, ID, build(note))
        return isAllowed
    }

    override fun takeAway(tag: String) = manager.cancel(tag, ID)

    override fun takeAwayAll(prefix: String) {
        for (one in manager.activeNotifications) {
            // The permanent one of the connection has no tag.
            val tag = one.tag ?: continue
            if (one.id == ID && tag.startsWith(prefix)) takeAway(tag)
        }
    }

    private fun build(note: Note): Notification {
        val builder = builder(note, note.title)
            .setVisibility(Notification.VISIBILITY_PRIVATE)
            .setPublicVersion(builder(note, note.publicTitle).build())
            .setContentIntent(open(note.tag, note.target))
            .setAutoCancel(note.goesWithTap)
        note.text?.let {
            val text = words(it)
            builder.setContentText(text).setStyle(Notification.BigTextStyle().bigText(text))
        }
        note.button?.let { builder.addAction(action(note, it)) }
        return builder.build()
    }

    private fun builder(note: Note, title: Word) =
        Notification.Builder(context, note.channel.id)
            .setSmallIcon(R.drawable.ic_notification)
            .setContentTitle(words(title))
            .apply { note.ts?.let { setWhen(it).setShowWhen(true) } }

    private fun words(word: Word) = context.getString(word.text, *word.args.toTypedArray())

    private fun action(note: Note, button: NoteButton): Notification.Action {
        val (label, intent) = when (button) {
            is NoteButton.Deny -> R.string.approval_deny to PendingIntent.getBroadcast(
                context,
                0,
                DenyReceiver.intent(context, button).setIdentifier(note.tag),
                PendingIntent.FLAG_IMMUTABLE,
            )
            NoteButton.Devices ->
                R.string.devices_title to open(note.tag, Target.Devices)
        }
        return Notification.Action.Builder(null, context.getString(label), intent).build()
    }

    private fun open(tag: String, target: Target) = PendingIntent.getActivity(
        context,
        0,
        // Android tells two of them apart by the identifier, and not by what is in the extras.
        intentFor(context, target).setIdentifier(tag),
        PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
    )

    private companion object {
        /** The same for all, because the tags are different. */
        const val ID = 10
    }
}

private const val OPENS = "dev.jackpilot.android.OPENS"
private const val SESSION = "dev.jackpilot.android.SESSION"
private const val NAME = "dev.jackpilot.android.NAME"
private const val SEQ = "dev.jackpilot.android.SEQ"

/** Brings the app to the front as it is, instead of starting it once more on top. */
private fun intentFor(context: Context, target: Target): Intent {
    val intent = Intent(context, MainActivity::class.java)
        .addFlags(Intent.FLAG_ACTIVITY_CLEAR_TOP or Intent.FLAG_ACTIVITY_SINGLE_TOP)
    return when (target) {
        Target.App -> intent
        Target.Devices -> intent.putExtra(OPENS, "devices")
        is Target.Session -> intent.putExtra(OPENS, "session")
            .putExtra(SESSION, target.id)
            .putExtra(NAME, target.name)
            .putExtra(SEQ, target.seq)
    }
}

/**
 * What a tap on a notification wants. Any app can send such an intent, so it says only what to show:
 * nothing in it answers, sends or approves anything.
 */
internal fun targetOf(intent: Intent?): Target? {
    // The list of recent apps brings the last intent again.
    if (intent == null || intent.flags and Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY != 0) return null
    return try {
        when (intent.getStringExtra(OPENS)) {
            "devices" -> Target.Devices
            "session" -> {
                val id = intent.getStringExtra(SESSION)?.takeIf { WirePath.session(it) != null }
                id?.let {
                    val name = intent.getStringExtra(NAME).orEmpty().take(LONGEST_NAME)
                    Target.Session(it, name, intent.getLongExtra(SEQ, 0))
                }
            }
            else -> null
        }
    } catch (_: RuntimeException) {
        // Another app can put in what this one can't read.
        null
    }
}
