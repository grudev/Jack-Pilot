package dev.jackpilot.android.home

import android.Manifest
import android.annotation.SuppressLint
import android.content.ActivityNotFoundException
import android.content.Intent
import android.net.Uri
import android.provider.Settings
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts.RequestPermission
import androidx.activity.result.contract.ActivityResultContracts.StartActivityForResult
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.unit.dp
import dev.jackpilot.android.R
import dev.jackpilot.android.ui.components.ButtonKind
import dev.jackpilot.android.ui.components.JackButton
import dev.jackpilot.android.ui.components.JackSheet
import dev.jackpilot.android.ui.theme.JackColors
import dev.jackpilot.android.ui.theme.JackType

/**
 * Says why, and then lets Android ask.
 *
 * @param hasSession whether a session has become active while the app was in use
 */
// The Mac can only be reached over its own connection, never through a push service. So Doze would
// break what the app is for, which is when Google allows asking for this directly.
@SuppressLint("BatteryLife")
@Composable
internal fun QuestionSheet(questions: Questions, hasSession: Boolean) {
    LaunchedEffect(questions, hasSession) { if (hasSession) questions.begin() }
    val context = LocalContext.current
    val permission = rememberLauncherForActivityResult(RequestPermission()) { questions.answered() }
    val settings = rememberLauncherForActivityResult(StartActivityForResult()) {
        questions.answered()
    }
    val question = questions.current
    val shown = last(question) ?: Question.Notifications
    JackSheet(
        visible = question != null,
        title = stringResource(shown.title),
        onDismiss = questions::refuse,
        actions = {
            Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
                JackButton(
                    stringResource(R.string.action_continue),
                    {
                        when (questions.goOn()) {
                            Question.Notifications ->
                                permission.launch(Manifest.permission.POST_NOTIFICATIONS)
                            Question.Battery -> try {
                                settings.launch(
                                    Intent(
                                        Settings.ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS,
                                        Uri.fromParts("package", context.packageName, null),
                                    ),
                                )
                            } catch (_: ActivityNotFoundException) {
                                questions.answered()
                            }
                            null -> Unit
                        }
                    },
                    Modifier.fillMaxWidth(),
                )
                JackButton(
                    stringResource(R.string.ask_not_now),
                    questions::refuse,
                    Modifier.fillMaxWidth(),
                    kind = ButtonKind.Deny,
                )
            }
        },
    ) {
        Text(stringResource(shown.why), color = JackColors.Text, style = JackType.Body)
    }
}
