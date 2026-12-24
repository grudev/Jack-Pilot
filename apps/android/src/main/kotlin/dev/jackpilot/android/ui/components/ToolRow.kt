package dev.jackpilot.android.ui.components

import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.withStyle
import androidx.compose.ui.tooling.preview.Preview
import androidx.compose.ui.unit.dp
import dev.jackpilot.android.R
import dev.jackpilot.android.ui.theme.JackColors
import dev.jackpilot.android.ui.theme.JackPilotTheme
import dev.jackpilot.android.ui.theme.JackShapes
import dev.jackpilot.android.ui.theme.JackType

enum class ToolTone(internal val color: Color) {
    /** A step the machine takes. */
    Step(JackColors.Machine),

    /** Approved or finished well. */
    Safe(JackColors.Safe),

    /** Denied, refused or failed. */
    Refused(JackColors.Refused),
}

/** One step of a session: a coloured [verb], then what it acts on. */
@Composable
fun ToolRow(
    verb: String,
    detail: String,
    modifier: Modifier = Modifier,
    tone: ToolTone = ToolTone.Step,
) {
    Row(
        modifier = modifier
            .fillMaxWidth()
            .background(JackColors.ToolRow, JackShapes.Row)
            .semantics(mergeDescendants = true) {}
            .padding(horizontal = 14.dp, vertical = 9.dp),
        horizontalArrangement = Arrangement.spacedBy(8.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        when (tone) {
            ToolTone.Step -> Unit
            ToolTone.Safe ->
                InlineIcon(JackIcons.Check, stringResource(R.string.tool_safe), tone.color)
            ToolTone.Refused ->
                InlineIcon(JackIcons.Cross, stringResource(R.string.tool_refused), tone.color)
        }
        Text(
            text = buildAnnotatedString {
                withStyle(SpanStyle(tone.color, fontWeight = JackType.BodyStrong.fontWeight)) {
                    append(verb)
                }
                append(' ')
                append(detail)
            },
            modifier = Modifier.weight(1f),
            color = JackColors.Text,
            style = JackType.Body,
        )
    }
}

@Preview(showBackground = true, backgroundColor = 0xFF151A4A)
@Composable
private fun ToolRowPreview() {
    JackPilotTheme {
        Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
            ToolRow("Read", "tests/login.rs")
            ToolRow("You approved", "the test run", tone = ToolTone.Safe)
            ToolRow("You denied", "the test run", tone = ToolTone.Refused)
        }
    }
}
