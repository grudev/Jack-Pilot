package dev.jackpilot.android.ui.components

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.layout.Layout
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.tooling.preview.Preview
import androidx.compose.ui.unit.Constraints
import androidx.compose.ui.unit.dp
import dev.jackpilot.android.ui.theme.ColorPair
import dev.jackpilot.android.ui.theme.JackPairs
import dev.jackpilot.android.ui.theme.JackPilotTheme
import dev.jackpilot.android.ui.theme.JackShapes
import dev.jackpilot.android.ui.theme.JackSizes
import dev.jackpilot.android.ui.theme.JackType

enum class ButtonKind(internal val colors: ColorPair) {
    /** The main thing to do on a screen. */
    Main(JackPairs.You),
    Approve(JackPairs.Approve),
    Deny(JackPairs.Deny),
}

@Composable
fun JackButton(
    text: String,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
    kind: ButtonKind = ButtonKind.Main,
    enabled: Boolean = true,
) {
    Button(
        onClick = onClick,
        modifier = modifier.heightIn(min = JackSizes.TouchTarget),
        enabled = enabled,
        shape = JackShapes.Button,
        colors = ButtonDefaults.buttonColors(
            containerColor = kind.colors.container,
            contentColor = kind.colors.content,
            disabledContainerColor = JackPairs.Disabled.container,
            disabledContentColor = JackPairs.Disabled.content,
        ),
        contentPadding = PaddingValues(horizontal = 20.dp, vertical = 12.dp),
    ) {
        Text(text, style = JackType.BodyStrong, textAlign = TextAlign.Center)
    }
}

/**
 * Side by side when both labels fit on one line, otherwise one above the other.
 *
 * @param approveState what a screen reader says about the second button, such as why it is inactive
 */
@Composable
fun DecisionButtons(
    denyText: String,
    onDeny: () -> Unit,
    approveText: String,
    onApprove: () -> Unit,
    modifier: Modifier = Modifier,
    approveEnabled: Boolean = true,
    denyEnabled: Boolean = true,
    approveState: String? = null,
) {
    Layout(
        content = {
            JackButton(denyText, onDeny, kind = ButtonKind.Deny, enabled = denyEnabled)
            JackButton(
                approveText,
                onApprove,
                Modifier.semantics { approveState?.let { stateDescription = it } },
                kind = ButtonKind.Approve,
                enabled = approveEnabled,
            )
        },
        modifier = modifier.fillMaxWidth(),
    ) { (deny, approve), constraints ->
        val gap = 10.dp.roundToPx()
        val width = constraints.maxWidth
        val denyWidth = ((width - gap) / 2.5f).toInt()
        val approveWidth = width - gap - denyWidth
        val fits = deny.maxIntrinsicWidth(Constraints.Infinity) <= denyWidth &&
            approve.maxIntrinsicWidth(Constraints.Infinity) <= approveWidth
        if (fits) {
            val left = deny.measure(Constraints.fixedWidth(denyWidth))
            val right = approve.measure(Constraints.fixedWidth(approveWidth))
            layout(width, maxOf(left.height, right.height)) {
                left.placeRelative(0, 0)
                right.placeRelative(denyWidth + gap, 0)
            }
        } else {
            val top = deny.measure(Constraints.fixedWidth(width))
            val bottom = approve.measure(Constraints.fixedWidth(width))
            layout(width, top.height + gap + bottom.height) {
                top.placeRelative(0, 0)
                bottom.placeRelative(0, top.height + gap)
            }
        }
    }
}

@Preview(showBackground = true, backgroundColor = 0xFF151A4A)
@Composable
private fun ButtonPreview() {
    JackPilotTheme {
        Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
            JackButton("Scan code", {}, Modifier.fillMaxWidth())
            JackButton("Scan code", {}, Modifier.fillMaxWidth(), enabled = false)
            DecisionButtons("Deny", {}, "Approve", {})
        }
    }
}
