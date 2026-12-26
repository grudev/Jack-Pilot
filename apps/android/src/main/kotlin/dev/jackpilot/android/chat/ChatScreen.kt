package dev.jackpilot.android.chat

import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.tooling.preview.Preview
import dev.jackpilot.android.R
import dev.jackpilot.android.ui.components.JackTopBar
import dev.jackpilot.android.ui.components.shown
import dev.jackpilot.android.ui.theme.JackColors
import dev.jackpilot.android.ui.theme.JackPilotTheme

@Composable
internal fun ChatScreen(session: String, name: String, onBack: () -> Unit) {
    Column(
        Modifier
            .fillMaxSize()
            .background(JackColors.Screen),
    ) {
        val title = shown(name).ifEmpty { stringResource(R.string.chat_title) }
        JackTopBar(title, status = null, onBack = onBack)
    }
}

@Preview
@Composable
private fun ChatScreenPreview() {
    JackPilotTheme { ChatScreen("s1", "login-fix") {} }
}
