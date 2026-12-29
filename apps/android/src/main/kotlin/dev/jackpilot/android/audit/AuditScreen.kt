package dev.jackpilot.android.audit

import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.WindowInsetsSides
import androidx.compose.foundation.layout.add
import androidx.compose.foundation.layout.asPaddingValues
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.only
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawing
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyListState
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.remember
import androidx.compose.runtime.snapshotFlow
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalWindowInfo
import androidx.compose.ui.res.pluralStringResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.role
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.tooling.preview.Preview
import androidx.compose.ui.unit.dp
import dev.jackpilot.android.R
import dev.jackpilot.android.net.Cause
import dev.jackpilot.android.service.Answer
import dev.jackpilot.android.service.Connection
import dev.jackpilot.android.ui.components.CodeBlock
import dev.jackpilot.android.ui.components.ConnectionBanner
import dev.jackpilot.android.ui.components.JackButton
import dev.jackpilot.android.ui.components.JackSheet
import dev.jackpilot.android.ui.components.JackTopBar
import dev.jackpilot.android.ui.components.statusOf
import dev.jackpilot.android.ui.theme.JackColors
import dev.jackpilot.android.ui.theme.JackPairs
import dev.jackpilot.android.ui.theme.JackPilotTheme
import dev.jackpilot.android.ui.theme.JackShapes
import dev.jackpilot.android.ui.theme.JackSizes
import dev.jackpilot.android.ui.theme.JackType
import dev.jackpilot.core.session.LinkState
import dev.jackpilot.core.wire.AuditEntry
import dev.jackpilot.core.wire.ControlOp
import dev.jackpilot.core.wire.ControlResult

/** The most of the window that the sheet's list takes, so that its button stays in view. */
private const val SHEET_SHARE = 0.5f

@Composable
internal fun AuditScreen(onBack: () -> Unit) {
    // Gone with the screen, and with it all of the log that was read.
    val model = remember { AuditModel(Connection::request) }
    AuditScreen(model, Connection.state, Connection.cause, onBack)
}

@Composable
private fun AuditScreen(
    model: AuditModel,
    connection: LinkState,
    cause: Cause?,
    onBack: () -> Unit,
) {
    LaunchedEffect(model, connection) { model.connection(connection) }
    Column(
        Modifier
            .fillMaxSize()
            .background(JackColors.Screen),
    ) {
        JackTopBar(stringResource(R.string.audit_title), statusOf(connection), onBack = onBack)
        Entries(model, cause)
    }
    EntrySheet(model)
}

@Composable
private fun Entries(model: AuditModel, cause: Cause?) {
    val list = rememberLazyListState()
    Watch(model, list)
    val rows = model.rows
    val failure = model.failure
    LazyColumn(
        state = list,
        modifier = Modifier.fillMaxSize(),
        // As padding of the content, so that no row is cut off at a cutout or behind the buttons.
        contentPadding = WindowInsets.safeDrawing
            .only(WindowInsetsSides.Horizontal + WindowInsetsSides.Bottom)
            .add(WindowInsets(left = 14.dp, top = 16.dp, right = 14.dp, bottom = 16.dp))
            .asPaddingValues(),
        verticalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        cause?.let { item { ConnectionBanner(it) } }
        if (model.isAnotherLog) item { Notice(stringResource(R.string.audit_another_log)) }
        if (rows != null && !model.hasNewer) {
            item {
                JackButton(
                    stringResource(R.string.audit_newer),
                    model::startAnew,
                    Modifier.fillMaxWidth(),
                    enabled = !model.isLoading,
                )
            }
        }
        // Where the reader is when a page above, or the newest one, doesn't come.
        if (failure != null && failure.load != Load.Older) {
            item { TryAgain(failure, model::retry) }
        }
        items(rows.orEmpty(), key = { it.id }) { row ->
            // The heading is part of the row's item, so that the list keeps its place by entry.
            Column(verticalArrangement = Arrangement.spacedBy(12.dp)) {
                if (row.day != null) Heading(row.day)
                EntryRow(row) { model.choose(row.id) }
            }
        }
        if (model.isLoading) item { Paragraph(stringResource(R.string.audit_asking)) }
        if (failure?.load == Load.Older) item { TryAgain(failure, model::retry) }
    }
}

/** Tells the model which entries are in sight, and goes to the top when the list starts anew. */
@Composable
private fun Watch(model: AuditModel, list: LazyListState) {
    LaunchedEffect(model, list, model.starts) {
        if (model.starts > 0) list.scrollToItem(0)
        snapshotFlow {
            // The entries' keys are their ids; the other items have keys of another type.
            val ids = list.layoutInfo.visibleItemsInfo.mapNotNull { it.key as? Long }
            Triple(ids.firstOrNull(), ids.lastOrNull(), model.rows to model.isLoading)
        }.collect { (first, last) ->
            if (first != null && last != null) model.sees(first, last)
        }
    }
}

@Composable
private fun EntryRow(row: AuditRow, onClick: () -> Unit) {
    val first = listOfNotNull(row.time, row.who?.let { whoText(it) }).joinToString(" · ")
    val detail = listOfNotNull(first.ifEmpty { null }, row.session).joinToString("\n")
    Surface(
        onClick = onClick,
        modifier = Modifier
            .fillMaxWidth()
            .semantics { role = Role.Button },
        shape = JackShapes.Row,
        color = JackColors.Row,
        contentColor = JackColors.Text,
    ) {
        Column(
            modifier = Modifier
                .heightIn(min = JackSizes.TouchTarget)
                .padding(horizontal = 15.dp, vertical = 13.dp),
            verticalArrangement = Arrangement.spacedBy(2.dp),
        ) {
            Text(
                wordsText(row.what),
                color = if (row.isQuiet) JackColors.SecondaryText else JackColors.Text,
                style = JackType.Body,
            )
            if (detail.isNotEmpty()) {
                Text(detail, color = JackColors.SecondaryText, style = JackType.Small)
            }
        }
    }
}

@Composable
private fun whoText(who: Who): String = when (who) {
    Who.Phone -> stringResource(R.string.audit_this_phone)
    Who.Mac -> stringResource(R.string.audit_your_mac)
    is Who.Device -> if (who.name == null) who.short else "${who.name} (${who.short})"
}

@Composable
private fun wordsText(words: Words): String = words.asIs ?: if (words.plural != 0) {
    pluralStringResource(words.plural, words.count, words.count)
} else {
    stringResource(words.text, *words.args.toTypedArray())
}

@Composable
private fun EntrySheet(model: AuditModel) {
    val chosen = model.sheet
    // Still drawn while the sheet moves away.
    val kept = remember { arrayOf(chosen) }
    if (chosen != null) kept[0] = chosen
    val sheet = kept[0]
    val window = with(LocalDensity.current) { LocalWindowInfo.current.containerSize.height.toDp() }
    JackSheet(
        visible = chosen != null,
        title = sheet?.let { wordsText(it.row.what) }.orEmpty(),
        onDismiss = model::dismiss,
        actions = {
            JackButton(
                stringResource(R.string.audit_close),
                model::dismiss,
                Modifier.fillMaxWidth(),
            )
        },
    ) {
        if (sheet == null) return@JackSheet
        // A list, so that only what is in sight of a long text is laid out.
        LazyColumn(Modifier.heightIn(max = window * SHEET_SHARE)) {
            sheet.row.who?.let { item { Paragraph(whoText(it)) } }
            items(sheet.facts) { fact ->
                Column(Modifier.padding(top = 10.dp)) {
                    Text(
                        stringResource(fact.label),
                        color = JackColors.SecondaryText,
                        style = JackType.Small,
                    )
                    Text(
                        fact.value,
                        color = JackColors.Text,
                        style = if (fact.isExact) JackType.Code else JackType.Body,
                    )
                }
            }
            items(sheet.pieces.size) { index ->
                // The line end at a cut would show as an empty line.
                CodeBlock(
                    readable(sheet.pieces[index].removeSuffix("\n")),
                    Modifier.padding(top = if (index == 0) 14.dp else 2.dp),
                )
            }
        }
    }
}

@Composable
private fun Heading(text: String) = Text(
    text,
    modifier = Modifier.semantics { heading() },
    color = JackColors.SecondaryText,
    style = JackType.BodyStrong,
)

@Composable
private fun Paragraph(text: String) = Text(text, color = JackColors.Text, style = JackType.Body)

/** Also read out when it appears. */
@Composable
private fun Notice(text: String) = Text(
    text,
    modifier = Modifier
        .fillMaxWidth()
        .background(JackPairs.Deny.container, JackShapes.Row)
        .semantics { liveRegion = LiveRegionMode.Polite }
        .padding(horizontal = 15.dp, vertical = 12.dp),
    color = JackPairs.Deny.content,
    style = JackType.Body,
)

@Composable
private fun TryAgain(failure: Failure, onRetry: () -> Unit) {
    Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
        Notice(failure.message ?: stringResource(R.string.audit_no_page))
        JackButton(stringResource(R.string.audit_try_again), onRetry, Modifier.fillMaxWidth())
    }
}

@Preview
@Composable
private fun AuditScreenPreview() {
    val entry = AuditEntry(1, 0, "log_created")
    val model = AuditModel({ op: ControlOp, answer ->
        if (op is ControlOp.ListAudit) {
            answer(Answer.Result(ControlResult.Audit(listOf(entry), null)))
        }
    })
    model.connection(LinkState.Live)
    JackPilotTheme { AuditScreen(model, LinkState.Live, null) {} }
}
