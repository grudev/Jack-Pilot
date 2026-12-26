package dev.jackpilot.android.service

import android.app.AlarmManager
import android.content.Context
import android.os.Handler
import android.os.HandlerThread
import android.os.PowerManager
import android.os.SystemClock
import dev.jackpilot.core.session.Scheduler
import java.time.Duration

/**
 * Runs the core on a thread of its own, because it also reads long messages there, and wakes the
 * phone when a wait is over.
 */
internal class SystemScheduler(context: Context) : Scheduler {
    private val thread = HandlerThread("connection").apply { start() }
    private val handler = Handler(thread.looper)
    private val alarms = context.getSystemService(AlarmManager::class.java)
    private val power = context.getSystemService(PowerManager::class.java)

    override fun post(task: () -> Unit) {
        handler.post(task)
    }

    override fun after(delay: Duration, task: () -> Unit): Scheduler.Timer =
        if (delay < SHORTEST_ALARM) wait(delay.toMillis(), task) else alarm(delay.toMillis(), task)

    /** Ends the thread after what was posted before. Stop everything that has a timer first. */
    fun quit() {
        thread.quitSafely()
    }

    private fun wait(millis: Long, task: () -> Unit): Scheduler.Timer {
        // The handler's clock stands still during sleep, so the phone must not fall asleep.
        val awake = power.newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "jackpilot:wait")
            .apply { setReferenceCounted(false) }
        var hasBegun = false
        val wait = Runnable {
            hasBegun = true
            task()
            if (awake.isHeld) awake.release()
        }
        awake.acquire(millis + 1_000)
        handler.postDelayed(wait, millis)
        return Scheduler.Timer {
            // The task cancels its own timer too, and still needs the phone awake then.
            if (hasBegun) return@Timer
            handler.removeCallbacks(wait)
            if (awake.isHeld) awake.release()
        }
    }

    private fun alarm(millis: Long, task: () -> Unit): Scheduler.Timer {
        // With a listener instead of an intent, an exact alarm needs no permission.
        val alarm = AlarmManager.OnAlarmListener(task)
        alarms.setExact(
            AlarmManager.ELAPSED_REALTIME_WAKEUP,
            SystemClock.elapsedRealtime() + millis,
            "connection",
            alarm,
            handler,
        )
        return Scheduler.Timer { alarms.cancel(alarm) }
    }

    private companion object {
        /** Android makes every shorter alarm of an app this long. */
        val SHORTEST_ALARM: Duration = Duration.ofSeconds(5)
    }
}
