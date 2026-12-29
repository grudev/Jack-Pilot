package dev.jackpilot.android.approval

import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyListScope
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import androidx.compose.runtime.withFrameNanos
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.layout.layout
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalWindowInfo
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.text
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.style.TextDirection
import androidx.compose.ui.unit.dp
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.LifecycleEventEffect
import dev.jackpilot.android.R
import dev.jackpilot.android.ui.components.DecisionButtons
import dev.jackpilot.android.ui.components.InlineIcon
import dev.jackpilot.android.ui.components.JackIcons
import dev.jackpilot.android.ui.components.JackListSheet
import dev.jackpilot.android.ui.components.JackTextField
import dev.jackpilot.android.ui.components.SheetLook
import dev.jackpilot.android.ui.theme.JackColors
import dev.jackpilot.android.ui.theme.JackPairs
import dev.jackpilot.android.ui.theme.JackShapes
import dev.jackpilot.android.ui.theme.JackSizes
import dev.jackpilot.android.ui.theme.JackType
import dev.jackpilot.core.wire.QuestionRequest

/** The most height of the texts above the buttons. What is longer scrolls. */
private val TextsHeight = 224.dp

/**
 * How high the texts above the buttons may be in a sheet with this much [room], in pixels. The list gets
 * what they leave. With large letters on a phone that lies on its side that could be less than its last
 * item needs, and then nobody could ever get to the end and approve.
 */
internal fun textsHeight(room: Int, most: Int): Int = minOf(most, room / 3)

/** What Jack asks, for as long as the Mac says that it is open. */
@Composable
internal fun ApprovalSheet(model: ApprovalModel) {
    val context = LocalContext.current
    val prompt = remember(context) { AndroidYesPrompt(context) }
    // Not on pause: Android's own question may pause the app.
    LifecycleEventEffect(Lifecycle.Event.ON_STOP) { model.stopped() }
    DisposableEffect(model) { onDispose { model.stopped() } }

    // What was shown last, for while the sheet moves away.
    var last by remember { mutableStateOf<OpenRequest?>(null) }
    model.sheet?.let { last = it }
    val open = last ?: return
    val look = remember(open) { SheetLook() }
    // The sheet has just gone from one request to the next, and that has to be seen.
    val earlier = model.noticeBefore(open)
        ?.let { stringResource(R.string.approval_about_earlier, said(it.word)) }
    JackListSheet(
        visible = model.sheet != null,
        title = stringResource(open.title),
        onDismiss = { model.notNow(open) },
        actions = {
            // Nothing that was pressed on one request goes on for the next.
            key(open) {
                Watch(model, open, look)
                Actions(model, open, look, prompt)
            }
        },
        isProtected = true,
        look = look,
    ) {
        earlier?.let { item { Problem(it) } }
        items(open.pieces) { Piece(it) }
        for (choice in open.choices) question(model, open, choice)
        if (open.explainsMarks) item { Quiet(stringResource(R.string.approval_marks)) }
    }
}

/** Tells the model what is on the screen. It is a part of the sheet, so it begins with its window. */
@Composable
private fun Watch(model: ApprovalModel, open: OpenRequest, look: SheetLook) {
    // Another sheet of ours or Android's own windows can lie over this one, and then nobody sees it.
    val isInFront = LocalWindowInfo.current.isWindowFocused
    LaunchedEffect(model, open, isInFront) {
        if (isInFront) model.uncovered(open) else model.covered(open)
    }
    LaunchedEffect(model, open, look, open.look, isInFront) {
        if (!isInFront) return@LaunchedEffect
        withFrameNanos {}
        model.shown(open)
        snapshotFlow { placeOf(look) }.collect { place ->
            if (place != null) model.looked(open, place)
        }
    }
}

private fun placeOf(look: SheetLook): SheetPlace? {
    val info = look.list.layoutInfo
    val last = info.visibleItemsInfo.lastOrNull() ?: return null
    return SheetPlace(
        isStill = look.isStill && !look.list.isScrollInProgress,
        isLast = last.index == info.totalItemsCount - 1,
        top = last.offset,
        bottom = last.offset + last.size,
        viewTop = info.viewportStartOffset,
        viewBottom = info.viewportEndOffset,
    )
}

@Composable
internal fun said(word: Word): String = stringResource(word.text, *word.args.toTypedArray())

@Composable
private fun Actions(
    model: ApprovalModel,
    open: OpenRequest,
    look: SheetLook,
    prompt: YesPrompt,
) {
    val isSent = model.isSent(open)
    val mayAnswer = model.isAnswerable && !isSent
    val isQuestion = open.request is QuestionRequest
    val isReady = if (isQuestion) open.isAnswered else open.isEndSeen
    val why = when {
        isSent -> R.string.approval_on_its_way
        !model.isAnswerable -> R.string.approval_no_connection
        isReady -> null
        isQuestion -> R.string.approval_not_all
        else -> R.string.approval_more
    }
    // A short request has its end in view already, and only waits for the sheet to lie still.
    val isShort = why == R.string.approval_more && !look.list.canScrollForward
    val reason = why?.let { stringResource(it) }
    Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
        Texts(open.problem, model.noticeOn(open)?.word, reason?.takeIf { !isShort })
        DecisionButtons(
            denyText = stringResource(
                if (isQuestion) R.string.approval_decline else R.string.approval_deny,
            ),
            onDeny = { if (isQuestion) model.decline(open) else model.deny(open) },
            approveText = stringResource(
                if (isQuestion) R.string.approval_send else R.string.approval_approve,
            ),
            onApprove = { if (isQuestion) model.answer(open) else model.approve(open, prompt) },
            approveEnabled = mayAnswer && isReady,
            denyEnabled = mayAnswer,
            approveState = reason,
        )
    }
}

@Composable
private fun Piece(piece: RequestPiece) {
    when (piece) {
        is RequestPiece.Heading -> Heading(stringResource(piece.text))
        is RequestPiece.Name -> Exact(
            piece.name,
            Modifier.padding(top = 10.dp),
            JackColors.SecondaryText,
        )
        // The pieces touch each other, so that they read as one text.
        is RequestPiece.Exact -> Exact(piece.text)
        is RequestPiece.Note -> Quiet(stringResource(piece.text))
        RequestPiece.End -> Quiet(stringResource(R.string.approval_end))
    }
}

private fun LazyListScope.question(model: ApprovalModel, open: OpenRequest, choice: Choice) {
    items(choice.header) { Exact(it, Modifier.padding(top = 10.dp), JackColors.SecondaryText) }
    items(choice.text) { Exact(it) }
    val isMulti = choice.question.multiSelect
    if (choice.options.isNotEmpty()) {
        item {
            Quiet(
                stringResource(
                    if (isMulti) R.string.approval_choose_several else R.string.approval_choose_one,
                ),
            )
        }
    }
    items(choice.options.size) { index ->
        Option(choice.options[index], choice.isChosen(index), isMulti) {
            model.choose(open, choice, index)
        }
    }
    item {
        JackTextField(
            value = choice.own,
            onValueChange = { model.write(open, choice, it) },
            label = stringResource(R.string.approval_own_words),
            modifier = Modifier.padding(vertical = 8.dp),
        )
    }
}

@Composable
private fun Option(option: OptionText, isChosen: Boolean, isMulti: Boolean, onTap: () -> Unit) {
    val tap = if (isMulti) {
        Modifier.toggleable(isChosen, role = Role.Checkbox) { onTap() }
    } else {
        Modifier.selectable(isChosen, role = Role.RadioButton, onClick = onTap)
    }
    Row(
        Modifier
            .padding(vertical = 5.dp)
            .fillMaxWidth()
            .clip(JackShapes.Row)
            .background(JackColors.Row)
            .then(if (isChosen) Modifier.border(3.dp, JackColors.You, JackShapes.Row) else Modifier)
            .then(tap)
            .heightIn(min = JackSizes.TouchTarget)
            .padding(horizontal = 15.dp, vertical = 13.dp),
        horizontalArrangement = Arrangement.spacedBy(10.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
            option.label.forEach { Written(it, JackColors.Text, JackType.Body) }
            option.description.forEach { Written(it, JackColors.SecondaryText, JackType.Small) }
            option.preview.forEach { Exact(it) }
        }
        // The role says it to a screen reader.
        if (isChosen) InlineIcon(JackIcons.Check, description = null, tint = JackColors.You)
    }
}

/** A text of Jack's on the ground that nothing of ours has. Long lines wrap. */
@Composable
private fun Exact(
    text: Marked,
    modifier: Modifier = Modifier,
    color: Color = JackPairs.Code.content,
) {
    Written(
        text,
        color,
        JackType.Code,
        modifier
            .fillMaxWidth()
            .background(JackPairs.Code.container)
            .padding(horizontal = 13.dp),
    )
}

/** With the signs that are not in the text itself in a colour of their own. */
@Composable
private fun Written(text: Marked, color: Color, style: TextStyle, modifier: Modifier = Modifier) {
    val drawn = remember(text) {
        buildAnnotatedString {
            append(text.text)
            for (mark in text.marks) {
                addStyle(SpanStyle(color = JackColors.Machine), mark.first, mark.last + 1)
            }
        }
    }
    Text(
        drawn,
        modifier.clearAndSetSemantics { this.text = AnnotatedString(text.spoken) },
        color = color,
        // A command begins at the left, whatever its first letter is.
        style = style.copy(textDirection = TextDirection.Ltr),
    )
}

@Composable
private fun Heading(text: String) {
    Text(
        text,
        Modifier
            .padding(top = 12.dp, bottom = 6.dp)
            .semantics { heading() },
        color = JackColors.Text,
        style = JackType.BodyStrong,
    )
}

@Composable
private fun Quiet(text: String) {
    Text(
        text,
        Modifier.padding(vertical = 8.dp),
        color = JackColors.SecondaryText,
        style = JackType.Small,
    )
}

/**
 * What stands in the way of a yes, what became of the last answer, and why a button waits. The first of
 * them is the newer one of the first two, and the last one is also the state of Approve or Send.
 */
@Composable
private fun Texts(problem: Word?, notice: Word?, reason: String?) {
    if (problem == null && notice == null && reason == null) return
    val scroll = rememberScrollState()
    LaunchedEffect(problem, notice) { scroll.scrollTo(0) }
    Column(
        Modifier
            .layout { texts, room ->
                val most = textsHeight(room.maxHeight, TextsHeight.roundToPx())
                val placed = texts.measure(room.copy(minHeight = 0, maxHeight = most))
                layout(placed.width, placed.height) { placed.place(0, 0) }
            }
            .verticalScroll(scroll),
        verticalArrangement = Arrangement.spacedBy(10.dp),
    ) {
        problem?.let { Problem(said(it)) }
        notice?.let { Problem(said(it)) }
        reason?.let {
            Text(
                it,
                Modifier.semantics { liveRegion = LiveRegionMode.Polite },
                color = JackColors.SecondaryText,
                style = JackType.Small,
            )
        }
    }
}

/** Also read out when it appears. */
@Composable
private fun Problem(text: String) {
    Text(
        text,
        Modifier
            .fillMaxWidth()
            .background(JackPairs.Deny.container, JackShapes.Row)
            .semantics { liveRegion = LiveRegionMode.Polite }
            .padding(horizontal = 15.dp, vertical = 12.dp),
        color = JackPairs.Deny.content,
        style = JackType.Body,
    )
}
