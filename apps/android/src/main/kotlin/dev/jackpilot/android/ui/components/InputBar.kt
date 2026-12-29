package dev.jackpilot.android.ui.components

import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.IconButtonDefaults
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.tooling.preview.Preview
import androidx.compose.ui.unit.dp
import dev.jackpilot.android.R
import dev.jackpilot.android.ui.theme.JackColors
import dev.jackpilot.android.ui.theme.JackPairs
import dev.jackpilot.android.ui.theme.JackPilotTheme
import dev.jackpilot.android.ui.theme.JackShapes
import dev.jackpilot.android.ui.theme.JackSizes
import dev.jackpilot.android.ui.theme.JackType

private const val MAX_LINES = 6

/** [Asking] from a tap on [Stop] until its answer comes. */
enum class StopButton { Stop, Asking }

/**
 * Grows with the text up to a few lines, then scrolls. With [enabled] off nothing can be typed
 * or sent, so [placeholder] should say why.
 *
 * @param stop null if there is nothing to stop. It stands in place of the send button, or beside it
 * when there is something to send.
 */
@Composable
fun InputBar(
    value: String,
    onValueChange: (String) -> Unit,
    onSend: () -> Unit,
    placeholder: String,
    modifier: Modifier = Modifier,
    enabled: Boolean = true,
    stop: StopButton? = null,
    onStop: () -> Unit = {},
) {
    Row(
        modifier = modifier
            .fillMaxWidth()
            .background(JackColors.Row, JackShapes.Input)
            .padding(start = 17.dp, end = 4.dp, top = 4.dp, bottom = 4.dp),
        horizontalArrangement = Arrangement.spacedBy(8.dp),
        verticalAlignment = Alignment.Bottom,
    ) {
        BasicTextField(
            value = value,
            onValueChange = onValueChange,
            modifier = Modifier.weight(1f),
            enabled = enabled,
            textStyle = JackType.Body.copy(
                color = if (enabled) JackColors.Text else JackColors.SecondaryText,
            ),
            maxLines = MAX_LINES,
            cursorBrush = SolidColor(JackColors.You),
            decorationBox = { field ->
                Box(
                    modifier = Modifier
                        .heightIn(min = JackSizes.TouchTarget)
                        .padding(vertical = 8.dp),
                    contentAlignment = Alignment.CenterStart,
                ) {
                    if (value.isEmpty()) {
                        Text(placeholder, color = JackColors.SecondaryText, style = JackType.Body)
                    }
                    field()
                }
            },
        )
        if (stop != null) StopTurn(stop, onStop)
        if (stop == null || value.isNotBlank()) {
            SendButton(onSend, enabled = enabled && value.isNotBlank())
        }
    }
}

@Composable
private fun StopTurn(stop: StopButton, onClick: () -> Unit) {
    Button(
        onClick = onClick,
        modifier = Modifier.heightIn(min = JackSizes.TouchTarget),
        enabled = stop == StopButton.Stop,
        shape = CircleShape,
        colors = ButtonDefaults.buttonColors(
            containerColor = JackPairs.Deny.container,
            contentColor = JackPairs.Deny.content,
            disabledContainerColor = JackPairs.Disabled.container,
            disabledContentColor = JackPairs.Disabled.content,
        ),
        contentPadding = PaddingValues(horizontal = 14.dp, vertical = 8.dp),
    ) {
        val text = when (stop) {
            StopButton.Stop -> R.string.chat_stop
            StopButton.Asking -> R.string.chat_stopping
        }
        Text(stringResource(text), style = JackType.BodyStrong)
    }
}

/** The filled circle appears only when there is something to send. */
@Composable
private fun SendButton(onClick: () -> Unit, enabled: Boolean) {
    IconButton(
        onClick = onClick,
        modifier = Modifier.size(JackSizes.TouchTarget),
        enabled = enabled,
        shape = CircleShape,
        colors = IconButtonDefaults.iconButtonColors(
            containerColor = JackPairs.You.container,
            contentColor = JackPairs.You.content,
            disabledContainerColor = Color.Transparent,
            disabledContentColor = JackColors.SecondaryText,
        ),
    ) {
        Icon(JackIcons.Send, stringResource(R.string.action_send), Modifier.size(24.dp))
    }
}

@Preview(showBackground = true, backgroundColor = 0xFF151A4A)
@Composable
private fun InputBarPreview() {
    JackPilotTheme {
        Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
            InputBar("", {}, {}, "Message Jack")
            InputBar("Fix the flaky login test", {}, {}, "Message Jack")
            InputBar("", {}, {}, "Message Jack", stop = StopButton.Stop)
            InputBar("And the logout", {}, {}, "Message Jack", stop = StopButton.Asking)
            InputBar("", {}, {}, "Offline. You can write when you’re back.", enabled = false)
        }
    }
}
