package dev.jackpilot.android.notify

import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawingPadding
import androidx.compose.foundation.layout.size
import androidx.compose.material3.IconButton
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.withFrameNanos
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalWindowInfo
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.tooling.preview.Preview
import androidx.compose.ui.unit.dp
import dev.jackpilot.android.R
import dev.jackpilot.android.approval.said
import dev.jackpilot.android.ui.components.InlineIcon
import dev.jackpilot.android.ui.components.JackButton
import dev.jackpilot.android.ui.components.JackIcons
import dev.jackpilot.android.ui.theme.JackColors
import dev.jackpilot.android.ui.theme.JackPilotTheme
import dev.jackpilot.android.ui.theme.JackShapes
import dev.jackpilot.android.ui.theme.JackSizes
import dev.jackpilot.android.ui.theme.JackType
import dev.jackpilot.core.Fingerprint
import dev.jackpilot.core.wire.ControlEvent

/** The test message from the setup, over whatever the app shows. */
@Composable
internal fun MessageCard(notifier: Notifier) {
    val message = notifier.message ?: return
    // A sheet is a window of its own, over this card.
    val isInFront = LocalWindowInfo.current.isWindowFocused
    LaunchedEffect(message, isInFront) {
        // The Mac is told only once it can be seen.
        withFrameNanos {}
        notifier.messageShown(message, isInFront)
    }
    val note = Note.test(message.text)
    // It takes no touches beside the card.
    Box(
        Modifier
            .fillMaxSize()
            .safeDrawingPadding()
            .padding(14.dp),
        contentAlignment = Alignment.BottomCenter,
    ) {
        Card(said(note.title), note.text?.let { said(it) }.orEmpty(), notifier::closeMessage)
    }
}

/** The devices that were paired with the Mac since this phone, until each card is closed. */
@Composable
internal fun DeviceCards(notifier: Notifier, onDevices: () -> Unit) {
    for (event in notifier.cards) {
        Card(
            stringResource(R.string.notify_device),
            said(Note.deviceText(event)),
            onClose = { notifier.closeCard(event) },
            onDevices = onDevices,
        )
    }
}

@Composable
private fun Card(title: String, text: String, onClose: () -> Unit, onDevices: (() -> Unit)? = null) {
    Row(
        Modifier
            .fillMaxWidth()
            .background(JackColors.Row, JackShapes.Row),
        verticalAlignment = Alignment.Top,
    ) {
        Column(
            Modifier
                .weight(1f)
                .padding(start = 15.dp, top = 12.dp, bottom = 12.dp),
            verticalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            Column(
                Modifier.semantics(mergeDescendants = true) { liveRegion = LiveRegionMode.Polite },
                verticalArrangement = Arrangement.spacedBy(4.dp),
            ) {
                Text(title, color = JackColors.Text, style = JackType.BodyStrong)
                Text(text, color = JackColors.Text, style = JackType.Body)
            }
            if (onDevices != null) JackButton(stringResource(R.string.devices_title), onDevices)
        }
        IconButton(onClick = onClose, modifier = Modifier.size(JackSizes.TouchTarget)) {
            InlineIcon(
                JackIcons.Cross,
                stringResource(R.string.home_notice_close),
                JackColors.Text,
            )
        }
    }
}

@Preview
@Composable
private fun CardPreview() {
    val event = ControlEvent.DevicePaired(Fingerprint.ofKey(byteArrayOf(1)), "My tablet", 1)
    JackPilotTheme {
        Card(stringResource(R.string.notify_device), said(Note.deviceText(event)), {}, {})
    }
}
