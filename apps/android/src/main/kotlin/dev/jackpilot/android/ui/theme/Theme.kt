package dev.jackpilot.android.ui.theme

import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.darkColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider

/** For Material's own parts, such as text selection. */
internal val MaterialColors = darkColorScheme(
    primary = JackPairs.You.container,
    onPrimary = JackPairs.You.content,
    primaryContainer = JackPairs.You.container,
    onPrimaryContainer = JackPairs.You.content,
    secondary = JackColors.Machine,
    onSecondary = JackColors.Code,
    tertiary = JackPairs.Approve.container,
    onTertiary = JackPairs.Approve.content,
    error = JackColors.Refused,
    onError = JackColors.Code,
    errorContainer = JackPairs.Deny.container,
    onErrorContainer = JackPairs.Deny.content,
    background = JackColors.Screen,
    onBackground = JackColors.Text,
    surface = JackColors.Screen,
    onSurface = JackColors.Text,
    surfaceVariant = JackColors.Row,
    onSurfaceVariant = JackColors.SecondaryText,
    surfaceContainerLowest = JackColors.Code,
    surfaceContainerLow = JackColors.TopBar,
    surfaceContainer = JackColors.ToolRow,
    surfaceContainerHigh = JackColors.Row,
    surfaceContainerHighest = JackColors.Bubble,
    outline = JackColors.SecondaryText,
    scrim = JackColors.Scrim,
)

/** The app is dark only, whatever the system setting says. */
@Composable
fun JackPilotTheme(content: @Composable () -> Unit) {
    CompositionLocalProvider(LocalJackMotion provides rememberJackMotion()) {
        MaterialTheme(
            colorScheme = MaterialColors,
            shapes = MaterialShapes,
            typography = MaterialTypography,
            content = content,
        )
    }
}
