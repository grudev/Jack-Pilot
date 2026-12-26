package dev.jackpilot.android.ui.components

import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.tooling.preview.Preview
import androidx.compose.ui.unit.dp
import dev.jackpilot.android.R
import dev.jackpilot.android.ui.theme.JackColors
import dev.jackpilot.android.ui.theme.JackPairs
import dev.jackpilot.android.ui.theme.JackPilotTheme
import dev.jackpilot.android.ui.theme.JackShapes
import dev.jackpilot.android.ui.theme.JackType

/** The form of a key that people compare by eye: four groups of four hex digits. */
@ConsistentCopyVisibility
data class ShortKey private constructor(val groups: List<String>) {
    /** Digit by digit, so a screen reader doesn't read a group as a number or a word. */
    internal val spoken: String
        get() = groups.joinToString(", ") { it.toList().joinToString(" ") }

    companion object {
        private val Form = Regex("[0-9A-F]{4}(-[0-9A-F]{4}){3}")

        /** Null for anything else: a key in the wrong form must not be shown as if it were one. */
        fun parse(text: String): ShortKey? =
            if (Form.matches(text)) ShortKey(text.split('-')) else null
    }
}

enum class KeyOwner(internal val color: Color) {
    Mac(JackColors.Machine),
    Phone(JackColors.You),
}

enum class KeyMatch { Matches, Differs }

/**
 * [label] says whose key it is. [match] is null until the key has been compared. [large] is for a key
 * that somebody compares with another screen.
 */
@Composable
fun KeyDisplay(
    label: String,
    key: ShortKey,
    owner: KeyOwner,
    modifier: Modifier = Modifier,
    match: KeyMatch? = null,
    large: Boolean = false,
) {
    val differs = match == KeyMatch.Differs
    val quiet = if (differs) JackPairs.Deny.content else JackColors.SecondaryText
    val strong = when (match) {
        null -> owner.color
        KeyMatch.Matches -> JackColors.Safe
        KeyMatch.Differs -> JackPairs.Deny.content
    }
    Column(
        modifier = modifier
            .fillMaxWidth()
            .background(
                if (differs) JackPairs.Deny.container else JackColors.Row,
                JackShapes.Row,
            )
            .semantics(mergeDescendants = true) {}
            .padding(horizontal = 15.dp, vertical = 13.dp),
        verticalArrangement = Arrangement.spacedBy(2.dp),
    ) {
        Text(label, color = quiet, style = JackType.Small)
        // Pairs of groups, so that a narrow line breaks into two and two.
        FlowRow(
            modifier = Modifier.clearAndSetSemantics { contentDescription = key.spoken },
            horizontalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            for (pair in key.groups.chunked(2)) {
                Row(horizontalArrangement = Arrangement.spacedBy(10.dp)) {
                    for (group in pair) {
                        Text(
                            group,
                            color = strong,
                            softWrap = false,
                            style = if (large) JackType.LargeKey else JackType.Key,
                        )
                    }
                }
            }
        }
        if (match != null) {
            Row(
                horizontalArrangement = Arrangement.spacedBy(6.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                InlineIcon(
                    if (differs) JackIcons.Cross else JackIcons.Check,
                    description = null,
                    tint = strong,
                )
                Text(
                    stringResource(if (differs) R.string.key_differs else R.string.key_matches),
                    color = strong,
                    style = JackType.Small,
                )
            }
        }
    }
}

@Preview(showBackground = true, backgroundColor = 0xFF151A4A)
@Composable
private fun KeyDisplayPreview() {
    val mac = checkNotNull(ShortKey.parse("4F2A-91C0-7BD3-E865"))
    val phone = checkNotNull(ShortKey.parse("C81E-05F7-3A9D-6B42"))
    JackPilotTheme {
        Column(verticalArrangement = Arrangement.spacedBy(12.dp)) {
            KeyDisplay("In the code", mac, KeyOwner.Mac)
            KeyDisplay("This phone’s key", phone, KeyOwner.Phone)
            KeyDisplay("This phone’s key", phone, KeyOwner.Phone, large = true)
            KeyDisplay("On the network", mac, KeyOwner.Mac, match = KeyMatch.Matches)
            KeyDisplay("On the network", phone, KeyOwner.Mac, match = KeyMatch.Differs)
        }
    }
}
