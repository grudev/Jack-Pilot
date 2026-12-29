package dev.jackpilot.android.devices

import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.WindowInsetsSides
import androidx.compose.foundation.layout.add
import androidx.compose.foundation.layout.asPaddingValues
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.only
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawing
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.material3.IconButton
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.tooling.preview.Preview
import androidx.compose.ui.unit.dp
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.LifecycleEventEffect
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.lifecycle.repeatOnLifecycle
import dev.jackpilot.android.R
import dev.jackpilot.android.net.Cause
import dev.jackpilot.android.service.Answer
import dev.jackpilot.android.service.Connection
import dev.jackpilot.android.ui.components.ButtonKind
import dev.jackpilot.android.ui.components.ConnectionBanner
import dev.jackpilot.android.ui.components.InlineIcon
import dev.jackpilot.android.ui.components.JackButton
import dev.jackpilot.android.ui.components.JackIcons
import dev.jackpilot.android.ui.components.JackSheet
import dev.jackpilot.android.ui.components.JackTopBar
import dev.jackpilot.android.ui.components.ListRow
import dev.jackpilot.android.ui.components.OfflineBanner
import dev.jackpilot.android.ui.components.statusOf
import dev.jackpilot.android.ui.components.whyOff
import dev.jackpilot.android.ui.theme.JackColors
import dev.jackpilot.android.ui.theme.JackPairs
import dev.jackpilot.android.ui.theme.JackPilotTheme
import dev.jackpilot.android.ui.theme.JackShapes
import dev.jackpilot.android.ui.theme.JackSizes
import dev.jackpilot.android.ui.theme.JackType
import dev.jackpilot.core.Fingerprint
import dev.jackpilot.core.session.LinkState
import dev.jackpilot.core.wire.ControlOp
import dev.jackpilot.core.wire.ControlResult
import dev.jackpilot.core.wire.DeviceInfo
import kotlin.time.Duration.Companion.seconds
import kotlinx.coroutines.delay

/** How often the list is asked for while the screen is in front. */
private val AGAIN = 15.seconds

@Composable
internal fun DevicesScreen(onBack: () -> Unit) {
    val context = LocalContext.current
    // Gone with the screen, and with it every question that it has asked.
    val model = remember(context) { DevicesModel(Connection::request, AndroidUnlock(context)) }
    DevicesScreen(model, Connection.state, Connection.cause, onBack)
}

@Composable
private fun DevicesScreen(
    model: DevicesModel,
    connection: LinkState,
    cause: Cause?,
    onBack: () -> Unit,
) {
    LaunchedEffect(model, connection) { model.connection(connection) }
    val owner = LocalLifecycleOwner.current
    LaunchedEffect(model, owner) {
        owner.repeatOnLifecycle(Lifecycle.State.RESUMED) {
            while (true) {
                model.refresh()
                delay(AGAIN)
            }
        }
    }
    // Not on pause: Android's own question may pause the app.
    LifecycleEventEffect(Lifecycle.Event.ON_STOP) { model.withdraw() }
    DisposableEffect(model) { onDispose { model.withdraw() } }
    Column(
        Modifier
            .fillMaxSize()
            .background(JackColors.Screen),
    ) {
        JackTopBar(stringResource(R.string.devices_title), statusOf(connection), onBack = onBack)
        Devices(model, cause)
    }
    RemoveSheet(model, connection, cause)
}

@Composable
private fun Devices(model: DevicesModel, cause: Cause?) {
    val devices = model.devices
    LazyColumn(
        modifier = Modifier.fillMaxSize(),
        // As padding of the content, so that no row is cut off at a cutout or behind the buttons.
        contentPadding = WindowInsets.safeDrawing
            .only(WindowInsetsSides.Horizontal + WindowInsetsSides.Bottom)
            .add(WindowInsets(left = 14.dp, top = 16.dp, right = 14.dp, bottom = 16.dp))
            .asPaddingValues(),
        verticalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        cause?.let { item { ConnectionBanner(it) } }
        model.notice?.let { item { NoticeText(it, model::closeNotice) } }
        if (devices == null) {
            if (model.isLive) item { Paragraph(stringResource(R.string.devices_asking)) }
        } else {
            items(devices, key = { it.fingerprint.toString() }) { device ->
                ListRow(
                    device.name,
                    { model.choose(device) },
                    detail = detailOf(device, model.removing == device.fingerprint),
                    enabled = model.isLive && model.removing == null,
                )
            }
        }
        item { Paragraph(stringResource(R.string.devices_lost_phone)) }
    }
}

@Composable
private fun detailOf(device: DeviceRow, isRemoving: Boolean): String {
    val lines = mutableListOf(device.short)
    for (detail in device.details) {
        lines += if (detail.value == null) {
            stringResource(detail.text)
        } else {
            stringResource(detail.text, detail.value)
        }
    }
    if (isRemoving) lines += stringResource(R.string.devices_removing)
    return lines.joinToString("\n")
}

@Composable
private fun RemoveSheet(model: DevicesModel, connection: LinkState, cause: Cause?) {
    val chosen = model.chosen
    // Still drawn while the sheet moves away.
    val kept = remember { arrayOf(chosen) }
    if (chosen != null) kept[0] = chosen
    val device = kept[0]
    JackSheet(
        visible = chosen != null,
        title = stringResource(R.string.devices_remove_title, device?.name.orEmpty()),
        onDismiss = model::dismiss,
        actions = {
            Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
                JackButton(
                    stringResource(R.string.devices_remove),
                    model::remove,
                    Modifier.fillMaxWidth(),
                    ButtonKind.Deny,
                    enabled = model.isLive,
                )
                JackButton(
                    stringResource(R.string.action_cancel),
                    model::dismiss,
                    Modifier.fillMaxWidth(),
                )
            }
        },
    ) {
        Paragraph(device?.short.orEmpty())
        Paragraph(stringResource(R.string.devices_remove_text))
        if (device?.isThis == true) {
            Paragraph(stringResource(R.string.devices_remove_this_phone))
        }
        if (model.needsScreenLock) Problem(stringResource(R.string.devices_screen_lock))
        whyOff(connection, cause)?.let { OfflineBanner(stringResource(it)) }
    }
}

@Composable
private fun Paragraph(text: String) = Text(text, color = JackColors.Text, style = JackType.Body)

/** Also read out when it appears. */
@Composable
private fun Problem(text: String) = Text(
    text,
    modifier = Modifier
        .fillMaxWidth()
        .background(JackPairs.Deny.container, JackShapes.Row)
        .semantics { liveRegion = LiveRegionMode.Polite }
        .padding(horizontal = 15.dp, vertical = 12.dp),
    color = JackPairs.Deny.content,
    style = JackType.Body,
)

@Composable
private fun NoticeText(notice: DevicesNotice, onClose: () -> Unit) {
    val text = when (notice) {
        is DevicesNotice.Ours -> if (notice.device == null) {
            stringResource(notice.text)
        } else {
            stringResource(notice.text, notice.device)
        }
        is DevicesNotice.FromMac -> notice.text
    }
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .background(JackPairs.Deny.container, JackShapes.Row),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Text(
            text,
            modifier = Modifier
                .weight(1f)
                .semantics { liveRegion = LiveRegionMode.Polite }
                .padding(start = 15.dp, top = 12.dp, bottom = 12.dp),
            color = JackPairs.Deny.content,
            style = JackType.Body,
        )
        IconButton(onClick = onClose, modifier = Modifier.size(JackSizes.TouchTarget)) {
            InlineIcon(
                JackIcons.Cross,
                stringResource(R.string.home_notice_close),
                JackPairs.Deny.content,
            )
        }
    }
}

@Preview
@Composable
private fun DevicesScreenPreview() {
    val key = Fingerprint.ofKey(byteArrayOf(1))
    val phone = DeviceInfo(key, "Pixel", 0, 0, connected = true, thisDevice = true)
    val unlock = object : Unlock {
        override val hasScreenLock = true

        override fun ask(device: DeviceRow, onStep: (UnlockStep) -> Unit): () -> Unit = {}
    }
    val model = DevicesModel(
        { _: ControlOp, answer -> answer(Answer.Result(ControlResult.Devices(listOf(phone)))) },
        unlock,
    )
    model.connection(LinkState.Live)
    JackPilotTheme { DevicesScreen(model, LinkState.Live, null) {} }
}
