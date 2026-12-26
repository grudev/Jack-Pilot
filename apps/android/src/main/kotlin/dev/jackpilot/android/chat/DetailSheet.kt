package dev.jackpilot.android.chat

import android.text.format.Formatter
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.dp
import dev.jackpilot.android.R
import dev.jackpilot.android.ui.components.JackButton
import dev.jackpilot.android.ui.components.JackListSheet
import dev.jackpilot.android.ui.theme.JackColors
import dev.jackpilot.android.ui.theme.JackPairs
import dev.jackpilot.android.ui.theme.JackType

/** The whole of a tool's input and output, or of a long text. */
@Composable
internal fun DetailSheet(model: ChatModel) {
    // What was shown last, for while the sheet moves away.
    var last by remember { mutableStateOf<OpenSheet?>(null) }
    model.sheet?.let { last = it }
    LaunchedEffect(model, model.sheet, model.items) { model.refreshSheet() }
    val open = last ?: return
    val context = LocalContext.current
    val title = open.verb?.let { "$it ${open.detail.orEmpty()}" }
        ?: stringResource(R.string.chat_whole_text)
    JackListSheet(
        visible = model.sheet != null,
        title = title,
        onDismiss = model::closeSheet,
        actions = { JackButton(stringResource(R.string.chat_close), model::closeSheet) },
    ) {
        itemsIndexed(open.pieces, key = { index, _ -> index }) { _, piece ->
            when (piece) {
                is SheetPiece.Heading -> Text(
                    stringResource(piece.text),
                    Modifier
                        .padding(vertical = 8.dp)
                        .semantics { heading() },
                    color = JackColors.Text,
                    style = JackType.BodyStrong,
                )
                // The pieces touch each other, so that they read as one text.
                is SheetPiece.Text -> Text(
                    piece.text.removeSuffix("\n"),
                    Modifier
                        .fillMaxWidth()
                        .background(JackPairs.Code.container)
                        .padding(horizontal = 13.dp),
                    color = JackPairs.Code.content,
                    style = JackType.Code,
                )
                is SheetPiece.Cut -> Note(
                    stringResource(
                        R.string.chat_output_cut,
                        Formatter.formatShortFileSize(context, piece.bytes),
                    ),
                )
                is SheetPiece.Note -> Note(stringResource(piece.text))
            }
        }
        if (open.isLoading) item { Note(stringResource(R.string.chat_loading_piece)) }
    }
}

@Composable
private fun Note(text: String) {
    Text(
        text,
        Modifier.padding(vertical = 8.dp),
        color = JackColors.SecondaryText,
        style = JackType.Small,
    )
}
