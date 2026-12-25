package dev.jackpilot.android.connect

import android.Manifest
import android.annotation.SuppressLint
import android.content.ClipData
import android.content.ClipDescription
import android.content.ClipboardManager
import android.content.Intent
import android.net.Uri
import android.os.PersistableBundle
import android.provider.Settings
import androidx.activity.compose.LocalActivity
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.FilterChip
import androidx.compose.material3.Text
import androidx.compose.material3.TextField
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.unit.dp
import dev.jackpilot.android.net.PhoneIdentity
import dev.jackpilot.android.service.ConnectionState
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
    val state = model.state
    val connected = state == ConnectionState.Connected
    Column(
        Modifier
            .fillMaxSize()
            .background(JackColors.Screen),
    ) {
        JackTopBar("Connection test", statusOf(state))
        Column(
            modifier = Modifier
                .weight(1f)
                .verticalScroll(rememberScrollState())
                .padding(horizontal = 14.dp, vertical = 12.dp),
            verticalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            model.problem?.let { OfflineBanner(it) }
            if (state == ConnectionState.Off) {
                CodeField(code) { code = it }
                JackButton(
                    "Connect",
                    { model.connect(code) },
                    Modifier.fillMaxWidth(),
                    enabled = code.isNotBlank() && model.identity != null,
                )
            } else {
                if (state is ConnectionState.Stopped) {
                    JackButton("Try again", model::tryAgain, Modifier.fillMaxWidth())
                }
                JackButton(
                    "Disconnect",
                    model::disconnect,
                    Modifier.fillMaxWidth(),
                    kind = ButtonKind.Deny,
                )
            }
            PingIntervals(model)
            Permissions(model)
            PushRegistration(model.push)
            JackButton("Save the log in Downloads", model::exportLog, Modifier.fillMaxWidth())
            model.exported?.let { Note(it) }
            for (line in model.log.lines.asReversed()) Note(line, JackColors.Text)
            model.identity?.let { PhoneKey(it) }
            Note(model.keyPlace)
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

private fun statusOf(state: ConnectionState): ConnectionStatus = when (state) {
    ConnectionState.Connected -> ConnectionStatus.Connected
    ConnectionState.Connecting -> ConnectionStatus.Connecting
    else -> ConnectionStatus.Offline
}

@Composable
private fun CodeField(code: String, onChange: (String) -> Unit) {
    TextField(
        value = code,
        onValueChange = onChange,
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
}

@Composable
private fun PingIntervals(model: ConnectModel) {
    Note("Ping the Mac every")
    Row(horizontalArrangement = Arrangement.spacedBy(10.dp)) {
        for (interval in ConnectModel.PING_INTERVALS) {
            FilterChip(
                selected = interval == model.pingInterval,
                onClick = { model.changePingInterval(interval) },
                label = { Text("${interval.seconds} s", style = JackType.Small) },
            )
        }
    }
}

// The Mac can only be reached over its own connection, never through a push service. So Doze would
// break what the app is for, which is when Google allows asking for this directly.
@SuppressLint("BatteryLife")
@Composable
private fun Permissions(model: ConnectModel) {
    val context = LocalContext.current
    val ask = rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) {
        // The screen resumes after the dialog and reads the answer then.
    }
    Note(if (model.mayNotify) "Notifications: allowed" else "Notifications: NOT allowed")
    if (!model.mayNotify) {
        JackButton(
            "Allow notifications",
            { ask.launch(Manifest.permission.POST_NOTIFICATIONS) },
            Modifier.fillMaxWidth(),
        )
    }
    Note(
        if (model.mayRunFreely) {
            "Battery optimisation: off for this app"
        } else {
            "Battery optimisation: ON, Android may cut the connection"
        },
    )
    if (!model.mayRunFreely) {
        JackButton(
            "Turn battery optimisation off",
            {
                context.startActivity(
                    Intent(
                        Settings.ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS,
                        Uri.fromParts("package", context.packageName, null),
                    ),
                )
            },
            Modifier.fillMaxWidth(),
        )
    }
}

@Composable
private fun PushRegistration(push: PushProbe) {
    val activity = LocalActivity.current ?: return
    Note("Push: ${push.status}")
    val subscription = push.subscription
    if (subscription == null) {
        JackButton("Register for push", { push.register(activity) }, Modifier.fillMaxWidth())
        return
    }
    Note("Endpoint")
    Text(subscription.endpoint, color = JackColors.Text, style = JackType.Code)
    Note("Public key")
    Text(subscription.publicKey, color = JackColors.Text, style = JackType.Code)
    Note("Auth secret")
    Text(subscription.authSecret, color = JackColors.Text, style = JackType.Code)
    JackButton(
        "Copy for push_send",
        {
            val clip = ClipData.newPlainText("push subscription", push.asJson)
            // Keeps it out of Android's preview of the clipboard.
            clip.description.extras = PersistableBundle().apply {
                putBoolean(ClipDescription.EXTRA_IS_SENSITIVE, true)
            }
            activity.getSystemService(ClipboardManager::class.java).setPrimaryClip(clip)
        },
        Modifier.fillMaxWidth(),
    )
    JackButton(
        "Unregister push",
        push::unregister,
        Modifier.fillMaxWidth(),
        kind = ButtonKind.Deny,
    )
}

@Composable
private fun Note(text: String, color: Color = JackColors.SecondaryText) {
    Text(text, color = color, style = JackType.Small)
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
