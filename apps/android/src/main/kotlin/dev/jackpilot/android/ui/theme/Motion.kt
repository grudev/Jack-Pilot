package dev.jackpilot.android.ui.theme

import android.content.ContentResolver
import android.database.ContentObserver
import android.os.Handler
import android.os.Looper
import android.provider.Settings
import androidx.compose.animation.core.CubicBezierEasing
import androidx.compose.animation.core.FiniteAnimationSpec
import androidx.compose.animation.core.snap
import androidx.compose.animation.core.tween
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.Immutable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.runtime.staticCompositionLocalOf
import androidx.compose.ui.platform.LocalContext

/** All movement in the app. With [reduced] set, everything jumps to its end state. */
@Immutable
data class JackMotion(val reduced: Boolean) {
    fun <T> fade(): FiniteAnimationSpec<T> = spec(FADE_MS)

    fun <T> move(): FiniteAnimationSpec<T> = spec(MOVE_MS)

    private fun <T> spec(millis: Int): FiniteAnimationSpec<T> =
        if (reduced) snap() else tween(millis, easing = Ease)

    companion object {
        const val FADE_MS = 350
        const val MOVE_MS = 500
        private val Ease = CubicBezierEasing(0.2f, 0.8f, 0.2f, 1f)
    }
}

val LocalJackMotion = staticCompositionLocalOf { JackMotion(reduced = false) }

/** Follows "Remove animations" in Android's settings, also while the app is open. */
@Composable
internal fun rememberJackMotion(): JackMotion {
    val resolver = LocalContext.current.contentResolver
    var motion by remember(resolver) { mutableStateOf(JackMotion(resolver.animationsRemoved())) }
    DisposableEffect(resolver) {
        val observer = object : ContentObserver(Handler(Looper.getMainLooper())) {
            override fun onChange(selfChange: Boolean) {
                motion = JackMotion(resolver.animationsRemoved())
            }
        }
        val uri = Settings.Global.getUriFor(Settings.Global.ANIMATOR_DURATION_SCALE)
        resolver.registerContentObserver(uri, false, observer)
        onDispose { resolver.unregisterContentObserver(observer) }
    }
    return motion
}

private fun ContentResolver.animationsRemoved(): Boolean =
    Settings.Global.getFloat(this, Settings.Global.ANIMATOR_DURATION_SCALE, 1f) == 0f
