package dev.jackpilot.android.ui.components

import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.tooling.preview.Preview
import androidx.compose.ui.unit.dp
import dev.jackpilot.android.ui.theme.JackColors
import dev.jackpilot.android.ui.theme.JackPairs
import dev.jackpilot.android.ui.theme.JackPilotTheme
import dev.jackpilot.android.ui.theme.JackShapes
import dev.jackpilot.android.ui.theme.JackSizes
import dev.jackpilot.android.ui.theme.JackType

/**
 * One line of text, with its [label] above, what is wrong with it below, and then a [hint]. The error
 * is on a filled ground, because red text is too weak on a sheet.
 */
@Composable
fun JackTextField(
    value: String,
    onValueChange: (String) -> Unit,
    label: String,
    modifier: Modifier = Modifier,
    hint: String? = null,
    error: String? = null,
    enabled: Boolean = true,
    onDone: () -> Unit = {},
) {
    Column(modifier.fillMaxWidth(), verticalArrangement = Arrangement.spacedBy(8.dp)) {
        Text(label, color = JackColors.Text, style = JackType.BodyMedium)
        BasicTextField(
            value = value,
            onValueChange = onValueChange,
            modifier = Modifier
                .fillMaxWidth()
                .semantics { contentDescription = label },
            enabled = enabled,
            textStyle = JackType.Body.copy(
                color = if (enabled) JackColors.Text else JackColors.SecondaryText,
            ),
            singleLine = true,
            keyboardOptions = KeyboardOptions(imeAction = ImeAction.Done),
            keyboardActions = KeyboardActions(onDone = { onDone() }),
            cursorBrush = SolidColor(JackColors.You),
            decorationBox = { field ->
                Box(
                    modifier = Modifier
                        .background(JackColors.Row, JackShapes.Row)
                        .heightIn(min = JackSizes.TouchTarget)
                        .padding(horizontal = 15.dp, vertical = 12.dp),
                    contentAlignment = Alignment.CenterStart,
                ) {
                    field()
                }
            },
        )
        if (error != null) {
            Text(
                error,
                modifier = Modifier
                    .fillMaxWidth()
                    .background(JackPairs.Deny.container, JackShapes.Row)
                    .semantics { liveRegion = LiveRegionMode.Polite }
                    .padding(horizontal = 15.dp, vertical = 12.dp),
                color = JackPairs.Deny.content,
                style = JackType.Body,
            )
        }
        if (hint != null) Text(hint, color = JackColors.Text, style = JackType.Small)
    }
}

@Preview(showBackground = true, backgroundColor = 0xFF2B3389)
@Composable
private fun TextFieldPreview() {
    JackPilotTheme {
        Column(verticalArrangement = Arrangement.spacedBy(14.dp)) {
            JackTextField("", {}, "Name", hint = "This name appears on your lock screen.")
            JackTextField("login-fix", {}, "Name", error = "the name is taken")
            JackTextField("login-fix", {}, "Name", enabled = false)
        }
    }
}
