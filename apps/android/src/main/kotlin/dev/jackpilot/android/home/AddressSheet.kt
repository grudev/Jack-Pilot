package dev.jackpilot.android.home

import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.ui.Modifier
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import dev.jackpilot.android.R
import dev.jackpilot.android.ui.components.JackButton
import dev.jackpilot.android.ui.components.JackSheet
import dev.jackpilot.android.ui.components.JackTextField
import dev.jackpilot.android.ui.theme.JackColors
import dev.jackpilot.android.ui.theme.JackType
import dev.jackpilot.core.session.LinkState

/** Above the home screen and the chat, which both open it. */
@Composable
internal fun AddressSheet(model: AddressModel, connection: LinkState) {
    LaunchedEffect(model, connection) { if (connection == LinkState.Live) model.done() }
    JackSheet(
        visible = model.isOpen,
        title = stringResource(R.string.address_title),
        onDismiss = model::dismiss,
        actions = {
            JackButton(
                stringResource(R.string.address_try),
                model::go,
                Modifier.fillMaxWidth(),
                enabled = !model.isTrying && model.text.isNotBlank(),
            )
        },
    ) {
        JackTextField(
            model.text,
            model::type,
            stringResource(R.string.address_label),
            hint = stringResource(R.string.address_hint),
            error = model.problem?.let { stringResource(it) },
            enabled = !model.isTrying,
            onDone = model::go,
        )
        if (model.isTrying) {
            Text(
                stringResource(R.string.address_trying),
                modifier = Modifier.semantics { liveRegion = LiveRegionMode.Polite },
                color = JackColors.Text,
                style = JackType.Body,
            )
        }
    }
}
