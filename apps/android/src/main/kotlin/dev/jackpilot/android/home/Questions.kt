package dev.jackpilot.android.home

import android.app.NotificationManager
import android.content.Context
import android.content.SharedPreferences
import android.os.PowerManager
import androidx.annotation.StringRes
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.core.content.edit
import androidx.lifecycle.ViewModel
import dev.jackpilot.android.R

/** What Android has to allow, in the order in which it is asked for. */
internal enum class Question(
    @StringRes val title: Int,
    /** Why, in one sentence, before Android's own dialog. */
    @StringRes val why: Int,
) {
    Notifications(R.string.ask_notifications_title, R.string.ask_notifications_why),
    Battery(R.string.ask_battery_title, R.string.ask_battery_why),
}

/**
 * Asks for each of them once in the life of the app, when the first session is there. After a no the
 * app goes on, and [refused] is what the home screen says about it. Main thread only.
 *
 * @param isAllowed what Android says now
 */
internal class Questions(
    private val preferences: SharedPreferences,
    private val isAllowed: (Question) -> Boolean,
) : ViewModel() {
    /** The one that is on the screen, with its reason. */
    var current by mutableStateOf<Question?>(null)
        private set

    /** What does not work without a permission, and where to give it. Null if nothing is missing. */
    @get:StringRes
    var refused by mutableStateOf<Int?>(null)
        private set

    /** Android's own dialog is in front. */
    private var isAtAndroid = false

    init {
        look()
    }

    /** A session has become active. */
    fun begin() {
        if (current == null && !isAtAndroid) next()
    }

    /** Yes to the reason: now Android asks. Call [answered] after that, whatever came of it. */
    fun goOn(): Question? {
        val question = current ?: return null
        keep(question)
        current = null
        isAtAndroid = true
        return question
    }

    fun answered() {
        isAtAndroid = false
        look()
        next()
    }

    fun refuse() {
        keep(current ?: return)
        look()
        next()
    }

    /** Looks again at what Android allows, which can change in its settings. */
    fun look() {
        val missing = Question.entries.filter { wasAsked(it) && !isAllowed(it) }
        refused = when (missing) {
            listOf(Question.Notifications) -> R.string.home_no_notifications
            listOf(Question.Battery) -> R.string.home_no_battery
            Question.entries -> R.string.home_no_both
            else -> null
        }
    }

    private fun next() {
        current = Question.entries.firstOrNull { !wasAsked(it) && !isAllowed(it) }
    }

    private fun wasAsked(question: Question) = preferences.all[question.name] == true

    private fun keep(question: Question) = preferences.edit { putBoolean(question.name, true) }

    companion object {
        fun of(app: Context) = Questions(
            app.getSharedPreferences("questions", Context.MODE_PRIVATE),
        ) { question ->
            when (question) {
                Question.Notifications ->
                    app.getSystemService(NotificationManager::class.java).areNotificationsEnabled()
                Question.Battery -> app.getSystemService(PowerManager::class.java)
                    .isIgnoringBatteryOptimizations(app.packageName)
            }
        }
    }
}
