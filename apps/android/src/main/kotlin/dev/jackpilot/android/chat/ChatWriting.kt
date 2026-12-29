package dev.jackpilot.android.chat

import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.WindowInsetsSides
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.only
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawing
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.remember
import androidx.compose.ui.Modifier
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.text
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.style.TextDirection
import androidx.compose.ui.unit.dp
import dev.jackpilot.android.R
import dev.jackpilot.android.approval.ApprovalModel
import dev.jackpilot.android.approval.canTurn
import dev.jackpilot.android.approval.inOrder
import dev.jackpilot.android.approval.said
import dev.jackpilot.android.ui.components.ButtonKind
import dev.jackpilot.android.ui.components.InputBar
import dev.jackpilot.android.ui.components.JackButton
import dev.jackpilot.android.ui.components.shown
import dev.jackpilot.android.ui.theme.JackColors
import dev.jackpilot.android.ui.theme.JackPairs
import dev.jackpilot.android.ui.theme.JackShapes
import dev.jackpilot.android.ui.theme.JackType

/** Below each card and hint, so that without any of them there is none. */
private val Gap = 8.dp

/** Below the list: what needs a word, and the field. */
@Composable
internal fun Writing(model: ChatModel) {
    Column(
        Modifier
            .fillMaxWidth()
            // The keyboard is one of these.
            .windowInsetsPadding(
                WindowInsets.safeDrawing.only(
                    WindowInsetsSides.Bottom + WindowInsetsSides.Horizontal,
                ),
            )
            .padding(horizontal = 14.dp, vertical = 8.dp),
    ) {
        AboveField { Words(model) }
        InputBar(
            value = model.field,
            onValueChange = model::write,
            onSend = model::send,
            placeholder = stringResource(R.string.chat_placeholder),
            stop = model.stop,
            onStop = model::stop,
        )
    }
}

/** Gets what the field below it leaves, and scrolls, so that long words never push Stop out of view. */
@Composable
internal fun ColumnScope.AboveField(words: @Composable () -> Unit) {
    Column(Modifier.weight(1f, fill = false).verticalScroll(rememberScrollState())) { words() }
}

@Composable
private fun Words(model: ChatModel) {
    ApprovalBar(model.approval)
    ResumeBar(model)
    model.notice?.let {
        Card {
            Said(stringResource(it))
            JackButton(stringResource(R.string.chat_close), model::closeNotice)
        }
    }
    // One at a time, the oldest first.
    model.returned.firstOrNull()?.let { ReturnedCard(model, it) }
    model.fieldProblem?.let { Hint(stringResource(it)) }
    if (model.saysGoesLater) Hint(stringResource(R.string.chat_goes_later))
    model.turnHint?.let { Hint(stringResource(it)) }
}

/** What became of a request that is not on the sheet, and the way back to those that are open. */
@Composable
private fun ApprovalBar(model: ApprovalModel) {
    model.notice?.takeIf { model.sheet == null }?.let {
        Card {
            Said(said(it.word))
            JackButton(stringResource(R.string.approval_close), model::closeNotice)
        }
    }
    if (model.showsBar) {
        Card {
            Said(stringResource(R.string.approval_waits))
            JackButton(stringResource(R.string.approval_show), model::openAgain)
        }
    }
}

@Composable
private fun ResumeBar(model: ChatModel) {
    LaunchedEffect(model, model.showsResume) { model.forgetResumeProblem() }
    if (!model.showsResume) return
    Card {
        Said(stringResource(R.string.chat_not_running))
        model.resumeProblem?.let {
            Said(stringResource(it.why, it.message.orEmpty()))
        }
        if (model.isResuming) Said(stringResource(R.string.home_starting))
        JackButton(
            stringResource(R.string.home_resume),
            model::resume,
            enabled = !model.isResuming,
        )
    }
}

@Composable
private fun ReturnedCard(model: ChatModel, one: Returned) {
    Card {
        Said(stringResource(one.why, one.message.orEmpty()))
        val text = one.text
        if (text != null && !one.isInField) Own(shown(text, PREVIEW, keepLines = true, keepEmoji = true))
        FlowRow(horizontalArrangement = Arrangement.spacedBy(10.dp)) {
            if (text != null && !one.isInField) {
                JackButton(
                    stringResource(R.string.chat_put_back),
                    { model.putBack(one) },
                    enabled = model.field.isEmpty(),
                )
            }
            JackButton(
                stringResource(R.string.chat_close),
                { model.seen(one) },
                kind = ButtonKind.Deny,
            )
        }
    }
}

@Composable
private fun Card(content: @Composable () -> Unit) {
    Column(
        Modifier
            .fillMaxWidth()
            .padding(bottom = Gap)
            .background(JackPairs.Deny.container, JackShapes.Row)
            .semantics { liveRegion = LiveRegionMode.Polite }
            .padding(horizontal = 15.dp, vertical = 12.dp),
        verticalArrangement = Arrangement.spacedBy(8.dp),
    ) { content() }
}

/**
 * A sentence for a card, which can name what Jack or the Mac wrote.
 *
 * @property drawn with its order kept, for the layout and nothing else
 * @property spoken the sentence itself, for a screen reader
 */
internal data class CardWords(val drawn: String, val spoken: String, val explainsOrder: Boolean)

internal fun cardWords(text: String) = CardWords(inOrder(text), text, text.canTurn)

@Composable
private fun Said(text: String) {
    val words = remember(text) { cardWords(text) }
    if (words.explainsOrder) {
        Text(
            stringResource(R.string.approval_order),
            color = JackPairs.Deny.content,
            style = JackType.Small,
        )
    }
    Text(
        words.drawn,
        Modifier.clearAndSetSemantics { this.text = AnnotatedString(words.spoken) },
        color = JackPairs.Deny.content,
        style = JackType.Body.copy(textDirection = TextDirection.Ltr),
    )
}

/** What the person wrote, in the order of its own script, as in its bubble. */
@Composable
private fun Own(text: String) {
    Text(text, color = JackPairs.Deny.content, style = JackType.Body)
}

@Composable
private fun Hint(text: String) {
    Text(
        text,
        Modifier.padding(bottom = Gap),
        color = JackColors.SecondaryText,
        style = JackType.Small,
    )
}
