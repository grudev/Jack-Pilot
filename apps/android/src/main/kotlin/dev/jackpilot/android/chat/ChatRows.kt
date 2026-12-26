package dev.jackpilot.android.chat

import android.text.format.Formatter
import androidx.compose.animation.core.RepeatMode
import androidx.compose.animation.core.animateFloat
import androidx.compose.animation.core.infiniteRepeatable
import androidx.compose.animation.core.rememberInfiniteTransition
import androidx.compose.animation.core.tween
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.State
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import dev.jackpilot.android.R
import dev.jackpilot.android.ui.components.Bubble
import dev.jackpilot.android.ui.components.ButtonKind
import dev.jackpilot.android.ui.components.JackButton
import dev.jackpilot.android.ui.components.Sender
import dev.jackpilot.android.ui.components.ToolRow
import dev.jackpilot.android.ui.components.ToolTone
import dev.jackpilot.android.ui.theme.JackColors
import dev.jackpilot.android.ui.theme.JackShapes
import dev.jackpilot.android.ui.theme.JackSizes
import dev.jackpilot.android.ui.theme.JackType
import dev.jackpilot.android.ui.theme.LocalJackMotion

/** One half of the breathing of the sign that Jack works. */
private const val BREATH_MS = 900

@Composable
internal fun ItemRow(model: ChatModel, item: ChatItem) {
    when (item) {
        is ChatItem.Said -> Said(model, item)
        is ChatItem.Tool -> Tool(model, item)
        is ChatItem.Note -> Note(model, item)
        is ChatItem.Lost -> LostCard(model, item)
        is ChatItem.Pending -> Pending(model, item)
        ChatItem.Working -> Working()
    }
}

@Composable
private fun Said(model: ChatModel, item: ChatItem.Said) {
    Column(Modifier.fillMaxWidth()) {
        val sender = if (item.who == Who.Jack) Sender.Jack else Sender.You
        val name = if (item.who == Who.Other) {
            item.name ?: stringResource(R.string.chat_another_device)
        } else {
            null
        }
        Bubble(item.text, sender, name = name)
        item.more?.let {
            val side = if (item.who == Who.Jack) Alignment.Start else Alignment.End
            ShowAll(model, it, Modifier.align(side))
        }
    }
}

@Composable
private fun ShowAll(model: ChatModel, source: Source, modifier: Modifier = Modifier) {
    TextButton(onClick = { model.open(source) }, modifier = modifier) {
        Text(
            stringResource(R.string.chat_show_all),
            color = JackColors.Machine,
            style = JackType.BodyStrong,
        )
    }
}

@Composable
private fun Tool(model: ChatModel, item: ChatItem.Tool) {
    val state = when (item.state) {
        ToolState.Running -> stringResource(R.string.chat_tool_running)
        ToolState.Failed -> stringResource(R.string.chat_tool_failed)
        ToolState.Done, ToolState.NoResult -> null
    }
    val detail = if (item.state == ToolState.NoResult) {
        stringResource(R.string.chat_no_result, item.detail)
    } else {
        item.detail
    }
    ToolRow(
        item.verb,
        detail,
        Modifier
            .heightIn(min = JackSizes.TouchTarget)
            .clickable(onClickLabel = stringResource(R.string.chat_show_all)) {
                model.open(item.source)
            }
            .semantics { if (state != null) stateDescription = state },
        tone = when (item.state) {
            ToolState.Done -> ToolTone.Safe
            ToolState.Failed -> ToolTone.Refused
            ToolState.Running, ToolState.NoResult -> ToolTone.Step
        },
    )
}

@Composable
private fun Note(model: ChatModel, item: ChatItem.Note) {
    val context = LocalContext.current
    val args = item.args.map {
        if (it is Long) Formatter.formatShortFileSize(context, it) else it
    }
    Column(Modifier.fillMaxWidth(), horizontalAlignment = Alignment.CenterHorizontally) {
        Text(
            stringResource(item.text, *args.toTypedArray()),
            color = JackColors.SecondaryText,
            style = JackType.Small,
            textAlign = TextAlign.Center,
        )
        item.more?.let { ShowAll(model, it) }
    }
}

@Composable
private fun LostCard(model: ChatModel, item: ChatItem.Lost) {
    Column(
        Modifier
            .fillMaxWidth()
            .background(JackColors.Row, JackShapes.Row)
            .padding(horizontal = 15.dp, vertical = 12.dp),
        verticalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        CardText(stringResource(R.string.chat_turn_lost))
        for (line in item.prompts) {
            val who = line.name?.let {
                val name = it.ifEmpty { stringResource(R.string.chat_another_device) }
                stringResource(R.string.chat_from, name)
            } ?: stringResource(R.string.sender_you)
            Column(Modifier.semantics(mergeDescendants = true) {}) {
                Text(who, color = JackColors.SecondaryText, style = JackType.Small)
                CardText(line.preview)
            }
            when (model.buttonFor(line.prompt)) {
                LostButton.None -> Unit
                LostButton.Send -> JackButton(
                    stringResource(R.string.chat_send_again),
                    { model.sendAgain(line.prompt) },
                )
                LostButton.Sent -> JackButton(
                    stringResource(R.string.chat_sent_again),
                    {},
                    enabled = false,
                )
            }
        }
        if (item.mayBeIncomplete) CardText(stringResource(R.string.chat_maybe_more))
    }
}

@Composable
private fun CardText(text: String) {
    Text(text, color = JackColors.Text, style = JackType.Body)
}

@Composable
private fun Pending(model: ChatModel, item: ChatItem.Pending) {
    Column(
        Modifier.fillMaxWidth(),
        horizontalAlignment = Alignment.End,
        verticalArrangement = Arrangement.spacedBy(6.dp),
    ) {
        Bubble(item.text, Sender.You)
        item.more?.let { ShowAll(model, it) }
        val status = if (item.isLeftOver) R.string.chat_not_sent_yet else R.string.chat_waiting
        Quiet(stringResource(status))
        if (item.mayBeThere) Quiet(stringResource(R.string.chat_may_be_there))
        Row(horizontalArrangement = Arrangement.spacedBy(10.dp)) {
            if (item.isLeftOver) {
                JackButton(
                    stringResource(R.string.chat_delete),
                    { model.withdraw(item.id) },
                    kind = ButtonKind.Deny,
                )
                JackButton(
                    stringResource(R.string.action_send),
                    { model.sendLeftOver(item.id) },
                )
            } else {
                JackButton(
                    stringResource(R.string.chat_withdraw),
                    { model.withdraw(item.id) },
                    kind = ButtonKind.Deny,
                )
            }
        }
    }
}

@Composable
private fun Quiet(text: String) {
    Text(text, color = JackColors.SecondaryText, style = JackType.Small, textAlign = TextAlign.End)
}

@Composable
private fun Working() {
    val alpha = breathing()
    Row(
        Modifier.semantics(mergeDescendants = true) {},
        horizontalArrangement = Arrangement.spacedBy(8.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Box(
            Modifier
                .size(10.dp)
                // Read while drawing, so that nothing is composed anew for it.
                .graphicsLayer { this.alpha = alpha.value }
                .background(JackColors.Machine, CircleShape),
        )
        Text(
            stringResource(R.string.chat_working),
            color = JackColors.SecondaryText,
            style = JackType.Body,
        )
    }
}

/** Still, if animations are removed. */
@Composable
private fun breathing(): State<Float> {
    if (LocalJackMotion.current.reduced) return remember { mutableFloatStateOf(1f) }
    return rememberInfiniteTransition(label = "working").animateFloat(
        initialValue = 1f,
        targetValue = 0.3f,
        animationSpec = infiniteRepeatable(tween(BREATH_MS), RepeatMode.Reverse),
        label = "working",
    )
}
