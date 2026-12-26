package dev.jackpilot.android.ui.components

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.role
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.tooling.preview.Preview
import androidx.compose.ui.unit.dp
import dev.jackpilot.android.R
import dev.jackpilot.android.ui.theme.JackColors
import dev.jackpilot.android.ui.theme.JackPilotTheme
import dev.jackpilot.android.ui.theme.JackShapes
import dev.jackpilot.android.ui.theme.JackSizes
import dev.jackpilot.android.ui.theme.JackType

@Composable
fun ListRow(
    title: String,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
    detail: String? = null,
    selected: Boolean = false,
    enabled: Boolean = true,
) {
    Surface(
        onClick = onClick,
        enabled = enabled,
        modifier = modifier
            .fillMaxWidth()
            .semantics { role = Role.Button },
        shape = JackShapes.Row,
        color = JackColors.Row,
        contentColor = JackColors.Text,
        border = if (selected) BorderStroke(3.dp, JackColors.You) else null,
    ) {
        Row(
            modifier = Modifier
                .heightIn(min = JackSizes.TouchTarget)
                .padding(horizontal = 15.dp, vertical = 13.dp),
            horizontalArrangement = Arrangement.spacedBy(10.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
                // Grey, so that a row that does nothing doesn't look like one that does.
                val color = if (enabled) JackColors.Text else JackColors.SecondaryText
                Text(title, color = color, style = JackType.Body)
                if (detail != null) {
                    Text(detail, color = JackColors.SecondaryText, style = JackType.Small)
                }
            }
            if (selected) {
                InlineIcon(JackIcons.Check, stringResource(R.string.row_selected), JackColors.You)
            }
        }
    }
}

@Preview(showBackground = true, backgroundColor = 0xFF151A4A)
@Composable
private fun ListRowPreview() {
    JackPilotTheme {
        Column(verticalArrangement = Arrangement.spacedBy(12.dp)) {
            ListRow("shop-api", {}, detail = "On your Mac, idle", selected = true)
            ListRow("notes-sync", {}, detail = "On your Mac, idle")
        }
    }
}
