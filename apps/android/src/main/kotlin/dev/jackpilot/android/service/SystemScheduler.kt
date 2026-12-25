package dev.jackpilot.android.service

import android.app.AlarmManager
import android.content.Context
import android.os.Handler
import android.os.Looper
import android.os.PowerManager
import android.os.SystemClock
import java.time.Duration

/** Runs tasks on the main thread, and wakes the phone when a wait is over. */
internal class SystemScheduler(context: Context) : ConnectionKeeper.Scheduler {
    private val main = Handler(Looper.getMainLooper())
    private val alarms = context.getSystemService(AlarmManager::class.java)
    private val awake = context.getSystemService(PowerManager::class.java)
        .newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "jackpilot:wait")
        .apply { setReferenceCounted(false) }
    private var alarm: AlarmManager.OnAlarmListener? = null
    private var shortWait: Runnable? = null

    override fun post(task: () -> Unit) {
        main.post(task)
    }

    override fun wake(after: Duration, task: () -> Unit) {
        cancelWake()
        val millis = after.toMillis()
        if (after < SHORTEST_ALARM) {
            // The handler's clock stands still during sleep, so the phone must not fall asleep.
            awake.acquire(millis + 1_000)
            shortWait = Runnable(task).also { main.postDelayed(it, millis) }
        } else {
            // With a listener instead of an intent, an exact alarm needs no permission.
            alarm = AlarmManager.OnAlarmListener(task).also {
                alarms.setExact(
                    AlarmManager.ELAPSED_REALTIME_WAKEUP,
                    SystemClock.elapsedRealtime() + millis,
                    "reconnect",
                    it,
                    main,
                )
            }
        }
    }

    override fun cancelWake() {
        shortWait?.let(main::removeCallbacks)
        shortWait = null
        alarm?.let(alarms::cancel)
        alarm = null
        if (awake.isHeld) awake.release()
    }

    private companion object {
        /** Android makes every shorter alarm of an app this long. */
        val SHORTEST_ALARM: Duration = Duration.ofSeconds(5)
    }
}
