package dev.jackpilot.android.devices

import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.tooling.preview.Preview
import dev.jackpilot.android.R
import dev.jackpilot.android.ui.components.JackTopBar
import dev.jackpilot.android.ui.theme.JackColors
import dev.jackpilot.android.ui.theme.JackPilotTheme

@Composable
internal fun DevicesScreen(onBack: () -> Unit) {
    Column(
        Modifier
            .fillMaxSize()
            .background(JackColors.Screen),
    ) {
        JackTopBar(stringResource(R.string.devices_title), status = null, onBack = onBack)
    }
}

@Preview
@Composable
private fun DevicesScreenPreview() {
    JackPilotTheme { DevicesScreen {} }
}
