package dev.jackpilot.android.pairing

import android.Manifest
import android.content.pm.PackageManager
import android.view.WindowManager
import androidx.activity.compose.BackHandler
import androidx.activity.compose.LocalActivity
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Text
import androidx.compose.material3.TextField
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.tooling.preview.Preview
import androidx.compose.ui.unit.dp
import dev.jackpilot.android.R
import dev.jackpilot.android.ui.components.ButtonKind
import dev.jackpilot.android.ui.components.InlineIcon
import dev.jackpilot.android.ui.components.JackButton
import dev.jackpilot.android.ui.components.JackIcons
import dev.jackpilot.android.ui.components.JackTopBar
import dev.jackpilot.android.ui.components.KeyDisplay
import dev.jackpilot.android.ui.components.KeyMatch
import dev.jackpilot.android.ui.components.KeyOwner
import dev.jackpilot.android.ui.components.ShortKey
import dev.jackpilot.android.ui.theme.JackColors
import dev.jackpilot.android.ui.theme.JackPairs
import dev.jackpilot.android.ui.theme.JackPilotTheme
import dev.jackpilot.android.ui.theme.JackShapes
import dev.jackpilot.android.ui.theme.JackType
import dev.jackpilot.core.Fingerprint

@Composable
fun PairingScreens(model: PairingModel, state: PairingState) {
    // The code is on these two: in the text field, or in front of the camera.
    if (state is PairingState.Start || state is PairingState.Scan) NoScreenshots()
    // On the first screen of the app, back leaves the app.
    val isFirst = state is PairingState.Start || state is PairingState.Removed
    BackHandler(enabled = !isFirst, onBack = model::back)
    when (state) {
        is PairingState.Start -> StartScreen(model, state.problem)
        is PairingState.Scan -> ScanScreen(state.isForeign, model::back) {
            CameraPreview(
                onText = model::scanned,
                onFail = model::cameraFailed,
                modifier = Modifier.clip(JackShapes.Row),
            )
        }
        is PairingState.Check -> CheckScreen(state, model::agree, model::back)
        is PairingState.Confirm -> ConfirmScreen(state.phone, model::back)
        is PairingState.Paired -> PairedScreen(state.macName, model::back)
        PairingState.Removed -> RemovedScreen(model::pairAgain)
    }
}

@Composable
private fun RemovedScreen(onPairAgain: () -> Unit) {
    Page(stringResource(R.string.removed_title)) {
        Paragraph(stringResource(R.string.removed_text))
        WideButton(stringResource(R.string.action_pair_again), onPairAgain)
    }
}

@Composable
private fun StartScreen(model: PairingModel, problem: PairingProblem?) {
    val context = LocalContext.current
    val ask = rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) {
        if (it) model.openCamera() else model.cameraRefused()
    }
    Page(stringResource(R.string.pairing_title)) {
        if (problem != null) Notice(stringResource(problem.text))
        Paragraph(stringResource(R.string.pairing_intro))
        WideButton(
            stringResource(R.string.action_scan),
            {
                // Android asks only after this tap, and never by itself.
                val permission = Manifest.permission.CAMERA
                val isAllowed =
                    context.checkSelfPermission(permission) == PackageManager.PERMISSION_GRANTED
                if (isAllowed) model.openCamera() else ask.launch(permission)
            },
        )
        TextField(
            value = model.pasted,
            onValueChange = { model.pasted = it },
            modifier = Modifier.fillMaxWidth(),
            textStyle = JackType.Code,
            label = { Text(stringResource(R.string.pairing_code)) },
            // Keyboards learn nothing from a password.
            keyboardOptions = KeyboardOptions(
                autoCorrectEnabled = false,
                keyboardType = KeyboardType.Password,
            ),
            maxLines = 4,
        )
        WideButton(
            stringResource(R.string.action_continue),
            model::usePasted,
            enabled = model.pasted.isNotBlank(),
        )
    }
}

/**
 * The [picture] gets the space that is left, so the way to go on without it is always on the screen.
 * Only where next to nothing would be left does the page scroll, because a camera without a place on
 * the screen is off.
 */
@Composable
internal fun ScanScreen(isForeign: Boolean, onBack: () -> Unit, picture: @Composable () -> Unit) {
    BoxWithConstraints {
        val isLow = maxHeight < LOWEST_SCREEN * LocalDensity.current.fontScale
        Page(stringResource(R.string.scan_title), onBack, isScrolling = isLow) {
            Text(
                stringResource(if (isForeign) R.string.scan_foreign else R.string.scan_hint),
                modifier = Modifier.semantics { liveRegion = LiveRegionMode.Polite },
                color = JackColors.Text,
                style = JackType.Body,
            )
            Box(
                (if (isLow) Modifier.height(200.dp) else Modifier.weight(1f)).fillMaxWidth(),
                contentAlignment = Alignment.TopCenter,
            ) {
                picture()
            }
            WideButton(stringResource(R.string.action_paste_instead), onBack)
        }
    }
}

/** For the camera screen, with text of the usual size. */
private val LOWEST_SCREEN = 300.dp

@Composable
private fun CheckScreen(state: PairingState.Check, onAgree: () -> Unit, onBack: () -> Unit) {
    Page(stringResource(R.string.check_title), onBack) {
        if (state.isStranger) Notice(stringResource(R.string.check_stranger))
        Key(R.string.key_in_code, state.inCode, KeyOwner.Mac)
        if (state.onNetwork == null) {
            Paragraph(stringResource(R.string.check_looking, state.macName))
        } else {
            val match = if (state.isStranger) KeyMatch.Differs else KeyMatch.Matches
            Key(R.string.key_on_network, state.onNetwork, KeyOwner.Mac, match)
        }
        if (state.isStranger) {
            // There is no way to go on with this one.
            WideButton(stringResource(R.string.action_cancel), onBack)
        } else {
            if (state.onNetwork != null) Paragraph(stringResource(R.string.check_same))
            WideButton(stringResource(R.string.action_pair), onAgree, enabled = state.isReady)
            WideButton(stringResource(R.string.action_cancel), onBack, kind = ButtonKind.Deny)
        }
    }
}

@Composable
private fun ConfirmScreen(phone: Fingerprint, onBack: () -> Unit) {
    // The user looks at the Mac now, and the answer comes over this connection.
    val view = LocalView.current
    DisposableEffect(view) {
        view.keepScreenOn = true
        onDispose { view.keepScreenOn = false }
    }
    Page(stringResource(R.string.confirm_title), onBack) {
        Paragraph(stringResource(R.string.confirm_text))
        Key(R.string.key_of_phone, phone, KeyOwner.Phone, large = true)
        WideButton(stringResource(R.string.action_cancel), onBack, kind = ButtonKind.Deny)
    }
}

@Composable
private fun PairedScreen(macName: String, onDone: () -> Unit) {
    Page(stringResource(R.string.paired_title)) {
        Row(
            horizontalArrangement = Arrangement.spacedBy(8.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            InlineIcon(JackIcons.Check, description = null, tint = JackColors.Safe)
            Paragraph(stringResource(R.string.paired_text, macName))
        }
        WideButton(stringResource(R.string.action_done), onDone)
    }
}

@Composable
private fun NoScreenshots() {
    val window = LocalActivity.current?.window
    DisposableEffect(window) {
        window?.addFlags(WindowManager.LayoutParams.FLAG_SECURE)
        onDispose { window?.clearFlags(WindowManager.LayoutParams.FLAG_SECURE) }
    }
}

@Composable
private fun Page(
    title: String,
    onBack: (() -> Unit)? = null,
    isScrolling: Boolean = true,
    content: @Composable ColumnScope.() -> Unit,
) {
    Column(
        Modifier
            .fillMaxSize()
            .background(JackColors.Screen)
            .navigationBarsPadding()
            .imePadding(),
    ) {
        JackTopBar(title, status = null, onBack = onBack)
        Column(
            modifier = Modifier
                .weight(1f)
                .then(if (isScrolling) Modifier.verticalScroll(rememberScrollState()) else Modifier)
                .padding(horizontal = 14.dp, vertical = 16.dp),
            verticalArrangement = Arrangement.spacedBy(14.dp),
            content = content,
        )
    }
}

/** Why it did not work. */
@Composable
private fun Notice(text: String) {
    Text(
        text,
        modifier = Modifier
            .fillMaxWidth()
            .background(JackPairs.Deny.container, JackShapes.Row)
            .semantics { liveRegion = LiveRegionMode.Polite }
            .padding(horizontal = 15.dp, vertical = 12.dp),
        color = JackPairs.Deny.content,
        style = JackType.Body,
    )
}

@Composable
private fun Paragraph(text: String) = Text(text, color = JackColors.Text, style = JackType.Body)

@Composable
private fun WideButton(
    text: String,
    onClick: () -> Unit,
    kind: ButtonKind = ButtonKind.Main,
    enabled: Boolean = true,
) = JackButton(text, onClick, Modifier.fillMaxWidth(), kind, enabled)

@Composable
private fun Key(
    label: Int,
    key: Fingerprint,
    owner: KeyOwner,
    match: KeyMatch? = null,
    large: Boolean = false,
) {
    val short = checkNotNull(ShortKey.parse(key.short))
    KeyDisplay(stringResource(label), short, owner, match = match, large = large)
}

@Preview
@Composable
private fun CheckPreview() {
    val mac = Fingerprint.ofKey(byteArrayOf(1))
    JackPilotTheme { CheckScreen(PairingState.Check("My Mac", mac, mac, isReady = true), {}, {}) }
}

@Preview
@Composable
private fun StrangerPreview() {
    val mac = Fingerprint.ofKey(byteArrayOf(1))
    val other = Fingerprint.ofKey(byteArrayOf(2))
    JackPilotTheme { CheckScreen(PairingState.Check("My Mac", mac, other), {}, {}) }
}

@Preview
@Composable
private fun ConfirmPreview() {
    JackPilotTheme { ConfirmScreen(Fingerprint.ofKey(byteArrayOf(3))) {} }
}

@Preview
@Composable
private fun RemovedPreview() {
    JackPilotTheme { RemovedScreen {} }
}
