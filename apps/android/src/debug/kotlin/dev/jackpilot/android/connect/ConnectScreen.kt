package dev.jackpilot.android.connect

import android.content.ClipData
import android.content.ClipboardManager
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Text
import androidx.compose.material3.TextField
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.unit.dp
import dev.jackpilot.android.net.PhoneIdentity
import dev.jackpilot.android.ui.components.ButtonKind
import dev.jackpilot.android.ui.components.ConnectionStatus
import dev.jackpilot.android.ui.components.InputBar
import dev.jackpilot.android.ui.components.JackButton
import dev.jackpilot.android.ui.components.JackTopBar
import dev.jackpilot.android.ui.components.KeyDisplay
import dev.jackpilot.android.ui.components.KeyOwner
import dev.jackpilot.android.ui.components.OfflineBanner
import dev.jackpilot.android.ui.components.ShortKey
import dev.jackpilot.android.ui.theme.JackColors
import dev.jackpilot.android.ui.theme.JackType

@Composable
fun ConnectScreen(model: ConnectModel) {
    var code by rememberSaveable { mutableStateOf("") }
    var draft by rememberSaveable { mutableStateOf("") }
    val connected = model.status == ConnectionStatus.Connected
    Column(
        Modifier
            .fillMaxSize()
            .background(JackColors.Screen),
    ) {
        JackTopBar("Connection test", model.status)
        Column(
            modifier = Modifier
                .weight(1f)
                .verticalScroll(rememberScrollState())
                .padding(horizontal = 14.dp, vertical = 12.dp),
            verticalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            model.problem?.let { OfflineBanner(it) }
            TextField(
                value = code,
                onValueChange = { code = it },
                modifier = Modifier.fillMaxWidth(),
                textStyle = JackType.Code,
                label = { Text("Pairing code") },
                placeholder = { Text("jackpilot://pair?…") },
                keyboardOptions = KeyboardOptions(
                    autoCorrectEnabled = false,
                    keyboardType = KeyboardType.Uri,
                ),
                maxLines = 4,
            )
            if (model.status == ConnectionStatus.Offline) {
                JackButton(
                    "Connect",
                    { model.connect(code) },
                    Modifier.fillMaxWidth(),
                    enabled = code.isNotBlank() && model.identity != null,
                )
            } else {
                JackButton(
                    "Disconnect",
                    model::disconnect,
                    Modifier.fillMaxWidth(),
                    kind = ButtonKind.Deny,
                )
            }
            for (line in model.log) {
                Text(line, color = JackColors.Text, style = JackType.Small)
            }
            model.identity?.let { PhoneKey(it) }
            Text(model.keyPlace, color = JackColors.SecondaryText, style = JackType.Small)
        }
        InputBar(
            value = draft,
            onValueChange = { draft = it },
            onSend = { if (model.send(draft)) draft = "" },
            placeholder = if (connected) "Message" else "Connect first",
            modifier = Modifier
                .navigationBarsPadding()
                .imePadding()
                .padding(horizontal = 14.dp, vertical = 10.dp),
            enabled = connected,
        )
    }
}

@Composable
private fun PhoneKey(identity: PhoneIdentity) {
    val context = LocalContext.current
    val full = identity.fingerprint.toString()
    KeyDisplay(
        "This phone’s key",
        checkNotNull(ShortKey.parse(identity.fingerprint.short)),
        KeyOwner.Phone,
    )
    Text(full, color = JackColors.Text, style = JackType.Code)
    JackButton(
        "Copy full fingerprint",
        {
            context.getSystemService(ClipboardManager::class.java)
                .setPrimaryClip(ClipData.newPlainText("fingerprint", full))
        },
        Modifier.fillMaxWidth(),
    )
}
