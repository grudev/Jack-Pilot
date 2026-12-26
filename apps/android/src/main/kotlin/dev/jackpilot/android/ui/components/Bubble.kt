package dev.jackpilot.android.ui.components

import androidx.annotation.StringRes
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.layout.layout
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.tooling.preview.Preview
import androidx.compose.ui.unit.dp
import dev.jackpilot.android.R
import dev.jackpilot.android.ui.theme.ColorPair
import dev.jackpilot.android.ui.theme.JackColors
import dev.jackpilot.android.ui.theme.JackPairs
import dev.jackpilot.android.ui.theme.JackPilotTheme
import dev.jackpilot.android.ui.theme.JackShapes
import dev.jackpilot.android.ui.theme.JackType

enum class Sender(
    @StringRes internal val label: Int,
    internal val colors: ColorPair,
    internal val shape: RoundedCornerShape,
    internal val alignment: Alignment,
    internal val style: TextStyle,
) {
    You(
        R.string.sender_you,
        JackPairs.You,
        JackShapes.YourBubble,
        Alignment.CenterEnd,
        JackType.BodyMedium,
    ),
    Jack(
        R.string.sender_jack,
        JackPairs.Jack,
        JackShapes.JackBubble,
        Alignment.CenterStart,
        JackType.Body,
    ),
}

/**
 * Side and corner show who wrote it; a screen reader hears the sender's name first. A [name] is
 * shown above, for a prompt of another device.
 */
@Composable
fun Bubble(text: String, sender: Sender, modifier: Modifier = Modifier, name: String? = null) {
    val spoken = name ?: stringResource(sender.label)
    Column(modifier.fillMaxWidth()) {
        if (name != null) {
            Text(
                text = name,
                modifier = Modifier
                    .align(if (sender == Sender.Jack) Alignment.Start else Alignment.End)
                    // Said with the text.
                    .clearAndSetSemantics {},
                color = JackColors.SecondaryText,
                style = JackType.Small,
            )
        }
        Box(Modifier.fillMaxWidth(), contentAlignment = sender.alignment) {
            Text(
                text = text,
                modifier = Modifier
                    .maxWidthFraction(0.9f)
                    .semantics { contentDescription = "$spoken: $text" }
                    .background(sender.colors.container, sender.shape)
                    .padding(horizontal = 15.dp, vertical = 11.dp),
                color = sender.colors.content,
                style = sender.style,
            )
        }
    }
}

private fun Modifier.maxWidthFraction(fraction: Float) = layout { measurable, constraints ->
    val max = (constraints.maxWidth * fraction).toInt()
    val placeable = measurable.measure(constraints.copy(minWidth = 0, maxWidth = max))
    layout(placeable.width, placeable.height) { placeable.place(0, 0) }
}

@Preview(showBackground = true, backgroundColor = 0xFF151A4A)
@Composable
private fun BubblePreview() {
    JackPilotTheme {
        Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
            Bubble("Ready in shop-api.", Sender.Jack)
            Bubble("The login test is flaky. Find out why and fix it.", Sender.You)
        }
    }
}
