package dev.jackpilot.android.ui.components

import androidx.annotation.StringRes
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.WindowInsetsSides
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.only
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawing
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.material3.IconButton
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.tooling.preview.Preview
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import dev.jackpilot.android.R
import dev.jackpilot.android.ui.theme.JackColors
import dev.jackpilot.android.ui.theme.JackPilotTheme
import dev.jackpilot.android.ui.theme.JackSizes
import dev.jackpilot.android.ui.theme.JackType

enum class ConnectionStatus(
    @StringRes internal val label: Int,
    internal val icon: ImageVector,
    internal val color: Color,
) {
    Connected(R.string.status_connected, JackIcons.Check, JackColors.Safe),
    Connecting(R.string.status_connecting, JackIcons.Connecting, JackColors.SecondaryText),
    Offline(R.string.status_offline, JackIcons.Offline, JackColors.Refused),
}

/**
 * [title] is usually a session name. The status moves below it when both don't fit on a line. It is
 * null where there is no connection yet that could have one. [actions] sit at the end of the bar.
 */
@Composable
fun JackTopBar(
    title: String,
    status: ConnectionStatus?,
    modifier: Modifier = Modifier,
    onBack: (() -> Unit)? = null,
    // Also the sides: in landscape the navigation buttons or a cutout are there.
    windowInsets: WindowInsets = WindowInsets.safeDrawing.only(
        WindowInsetsSides.Top + WindowInsetsSides.Horizontal,
    ),
    actions: (@Composable () -> Unit)? = null,
) {
    Row(
        modifier = modifier
            .fillMaxWidth()
            .background(JackColors.TopBar)
            .windowInsetsPadding(windowInsets)
            .heightIn(min = 56.dp)
            .padding(
                start = if (onBack == null) 17.dp else 4.dp,
                end = if (actions == null) 17.dp else 4.dp,
            ),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        if (onBack != null) {
            IconButton(onClick = onBack, modifier = Modifier.size(JackSizes.TouchTarget)) {
                InlineIcon(
                    JackIcons.Back,
                    stringResource(R.string.action_back),
                    JackColors.Text,
                    size = 22.sp,
                )
            }
        }
        FlowRow(
            modifier = Modifier
                .weight(1f)
                .padding(vertical = 8.dp),
            horizontalArrangement = Arrangement.SpaceBetween,
            itemVerticalAlignment = Alignment.CenterVertically,
        ) {
            Text(
                text = title,
                modifier = Modifier
                    .padding(end = 12.dp)
                    .semantics { heading() },
                color = JackColors.Text,
                style = JackType.BodyStrong,
            )
            if (status != null) StatusLabel(status)
        }
        actions?.invoke()
    }
}

@Composable
private fun StatusLabel(status: ConnectionStatus) {
    Row(
        modifier = Modifier.semantics(mergeDescendants = true) {
            liveRegion = LiveRegionMode.Polite
        },
        horizontalArrangement = Arrangement.spacedBy(5.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        InlineIcon(status.icon, description = null, tint = status.color, size = 16.sp)
        Text(stringResource(status.label), color = status.color, style = JackType.Small)
    }
}

@Preview(showBackground = true, backgroundColor = 0xFF151A4A)
@Composable
private fun TopBarPreview() {
    JackPilotTheme {
        Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
            for (status in ConnectionStatus.entries) JackTopBar("login-fix", status)
            JackTopBar("login-fix", ConnectionStatus.Connected, onBack = {})
        }
    }
}
