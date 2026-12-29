package dev.jackpilot.android.ui.components

import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.expandVertically
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.shrinkVertically
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.tooling.preview.Preview
import androidx.compose.ui.unit.dp
import dev.jackpilot.android.R
import dev.jackpilot.android.ui.theme.JackPairs
import dev.jackpilot.android.ui.theme.JackPilotTheme
import dev.jackpilot.android.ui.theme.JackShapes
import dev.jackpilot.android.ui.theme.JackSizes
import dev.jackpilot.android.ui.theme.JackType
import dev.jackpilot.android.ui.theme.LocalJackMotion

/**
 * Says that the connection is lost, and why. The button with [action] is there if it does something.
 *
 * @param isQuiet the button is for the rarer case, and the [text] names what to do first
 */
@Composable
fun OfflineBanner(
    text: String,
    modifier: Modifier = Modifier,
    visible: Boolean = true,
    action: String = "",
    onAction: (() -> Unit)? = null,
    isQuiet: Boolean = false,
) {
    val motion = LocalJackMotion.current
    AnimatedVisibility(
        visible = visible,
        modifier = modifier,
        enter = fadeIn(motion.fade()) + expandVertically(motion.move()),
        exit = fadeOut(motion.fade()) + shrinkVertically(motion.move()),
    ) {
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .background(JackPairs.Offline.container, JackShapes.Row)
                .semantics(mergeDescendants = true) { liveRegion = LiveRegionMode.Polite }
                .padding(horizontal = 15.dp, vertical = 12.dp),
            horizontalArrangement = Arrangement.spacedBy(10.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            InlineIcon(
                JackIcons.Offline,
                stringResource(R.string.status_offline),
                JackPairs.Offline.content,
            )
            Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                Text(text, color = JackPairs.Offline.content, style = JackType.Body)
                when {
                    onAction == null -> Unit
                    isQuiet -> TextButton(onAction, Modifier.heightIn(min = JackSizes.TouchTarget)) {
                        Text(
                            action,
                            color = JackPairs.Offline.content,
                            style = JackType.BodyStrong,
                        )
                    }
                    else -> JackButton(action, onAction)
                }
            }
        }
    }
}

@Preview(showBackground = true, backgroundColor = 0xFF151A4A)
@Composable
private fun OfflineBannerPreview() {
    JackPilotTheme { OfflineBanner("No connection. Trying again.") }
}
