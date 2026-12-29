package dev.jackpilot.android.gallery

import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawingPadding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.dp
import dev.jackpilot.android.ui.components.Bubble
import dev.jackpilot.android.ui.components.ButtonKind
import dev.jackpilot.android.ui.components.CodeBlock
import dev.jackpilot.android.ui.components.ConnectionStatus
import dev.jackpilot.android.ui.components.DecisionButtons
import dev.jackpilot.android.ui.components.InlineIcon
import dev.jackpilot.android.ui.components.InputBar
import dev.jackpilot.android.ui.components.JackButton
import dev.jackpilot.android.ui.components.JackIcons
import dev.jackpilot.android.ui.components.JackSheet
import dev.jackpilot.android.ui.components.JackTextField
import dev.jackpilot.android.ui.components.JackTopBar
import dev.jackpilot.android.ui.components.KeyDisplay
import dev.jackpilot.android.ui.components.KeyMatch
import dev.jackpilot.android.ui.components.KeyOwner
import dev.jackpilot.android.ui.components.ListRow
import dev.jackpilot.android.ui.components.OfflineBanner
import dev.jackpilot.android.ui.components.Sender
import dev.jackpilot.android.ui.components.ShortKey
import dev.jackpilot.android.ui.components.StopButton
import dev.jackpilot.android.ui.components.ToolRow
import dev.jackpilot.android.ui.components.ToolTone
import dev.jackpilot.android.ui.theme.ColorPair
import dev.jackpilot.android.ui.theme.JackColors
import dev.jackpilot.android.ui.theme.JackPairs
import dev.jackpilot.android.ui.theme.JackShapes
import dev.jackpilot.android.ui.theme.JackType

enum class GalleryPage { Type, Session, Bars, Buttons, Rows, Sheet, LongSheet }

private val MacKey = checkNotNull(ShortKey.parse("4F2A-91C0-7BD3-E865"))
private val PhoneKey = checkNotNull(ShortKey.parse("C81E-05F7-3A9D-6B42"))
private val NoInsets = WindowInsets(0, 0, 0, 0)

@Composable
fun Gallery(page: GalleryPage, samples: Samples) {
    when (page) {
        GalleryPage.Type -> Page { TypePage(samples) }
        GalleryPage.Session -> SessionPage(samples)
        GalleryPage.Bars -> Page { BarsPage(samples) }
        GalleryPage.Buttons -> Page { ButtonsPage(samples) }
        GalleryPage.Rows -> Page { RowsPage(samples) }
        GalleryPage.Sheet -> {
            SessionPage(samples)
            QuestionSheet(samples, samples.command, samples.deny, samples.approve)
        }
        GalleryPage.LongSheet -> {
            SessionPage(samples)
            val command = List(6) { samples.longCommand }.joinToString(" && ")
            QuestionSheet(samples, command, samples.denyLong, samples.approveLong)
        }
    }
}

@Composable
private fun Page(content: @Composable ColumnScope.() -> Unit) {
    Column(
        modifier = Modifier
            .fillMaxSize()
            .background(JackColors.Screen)
            .safeDrawingPadding()
            .verticalScroll(rememberScrollState())
            .padding(17.dp),
        verticalArrangement = Arrangement.spacedBy(12.dp),
        content = content,
    )
}

@Composable
private fun TypePage(samples: Samples) {
    Text(samples.title, color = JackColors.Text, style = JackType.Title)
    Text(samples.question, color = JackColors.Text, style = JackType.SheetTitle)
    Text(samples.body, color = JackColors.Text, style = JackType.Body)
    Text(samples.body, color = JackColors.SecondaryText, style = JackType.Small)
    for (style in listOf(JackType.Title, JackType.Body, JackType.BodyMedium, JackType.BodyStrong)) {
        Text(samples.mixed, color = JackColors.Text, style = style)
    }
    CodeBlock(samples.mixed)
    Swatch("You", ColorPair(JackColors.You, JackColors.Screen))
    Swatch("Machine", ColorPair(JackColors.Machine, JackColors.Screen))
    Swatch("Safe", ColorPair(JackColors.Safe, JackColors.Screen))
    Swatch("Refused", ColorPair(JackColors.Refused, JackColors.Screen))
    Swatch("Top bar", ColorPair(JackColors.Text, JackColors.TopBar))
    Swatch("Tool row", ColorPair(JackColors.Text, JackColors.ToolRow))
    Swatch("Input and list row", ColorPair(JackColors.Text, JackColors.Row))
    Swatch("Jack’s bubble", JackPairs.Jack)
    Swatch("Sheet", ColorPair(JackColors.Text, JackColors.Sheet))
    Swatch("Code", JackPairs.Code)
    Swatch("Amber fill", JackPairs.You)
    Swatch("Approve", JackPairs.Approve)
    Swatch("Deny", JackPairs.Deny)
    Swatch("Offline", JackPairs.Offline)
}

@Composable
private fun Swatch(name: String, colors: ColorPair) {
    Text(
        text = name,
        modifier = Modifier
            .fillMaxWidth()
            .background(colors.container, JackShapes.Row)
            .padding(horizontal = 15.dp, vertical = 9.dp),
        color = colors.content,
        style = JackType.Body,
    )
}

/** Laid out like the phone on the design page, to compare the two. */
@Composable
private fun SessionPage(samples: Samples) {
    Column(
        Modifier
            .fillMaxSize()
            .background(JackColors.Screen),
    ) {
        JackTopBar(samples.sessionName, ConnectionStatus.Connected)
        Column(
            modifier = Modifier
                .weight(1f)
                .verticalScroll(rememberScrollState())
                .padding(horizontal = 14.dp, vertical = 12.dp),
            verticalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            Bubble(samples.ready, Sender.Jack)
            Bubble(samples.request, Sender.You)
            ToolRow(samples.read, "tests/login.rs")
            ToolRow(samples.search, samples.searchDetail)
            Bubble(samples.finding, Sender.Jack)
            ToolRow(samples.approved, samples.testRun, tone = ToolTone.Safe)
            ToolRow(samples.denied, samples.testRun, tone = ToolTone.Refused)
            Bubble(samples.longMessage, Sender.Jack)
            Bubble(samples.unbroken, Sender.You)
            Bubble(samples.unbroken, Sender.Jack)
            ToolRow(samples.read, samples.unbroken)
        }
        InputBar(
            value = "",
            onValueChange = {},
            onSend = {},
            placeholder = samples.placeholder,
            modifier = Modifier
                .navigationBarsPadding()
                .padding(horizontal = 14.dp, vertical = 10.dp),
        )
    }
}

@Composable
private fun BarsPage(samples: Samples) {
    for (status in ConnectionStatus.entries) {
        JackTopBar(samples.sessionName, status, windowInsets = NoInsets)
    }
    JackTopBar(
        samples.sessionName,
        ConnectionStatus.Connected,
        onBack = {},
        windowInsets = NoInsets,
    )
    JackTopBar(
        samples.longSessionName,
        ConnectionStatus.Offline,
        onBack = {},
        windowInsets = NoInsets,
    )
    OfflineBanner(samples.offline)
    OfflineBanner(samples.offlineLong)
    OfflineBanner(samples.offlineLong, action = samples.longButton, onAction = {})
    InputBar("", {}, {}, samples.placeholder)
    InputBar(samples.typed, {}, {}, samples.placeholder)
    InputBar(samples.typedLong, {}, {}, samples.placeholder)
    InputBar("", {}, {}, samples.placeholder, stop = StopButton.Stop)
    InputBar(samples.typed, {}, {}, samples.placeholder, stop = StopButton.Stop)
    InputBar(samples.typed, {}, {}, samples.placeholder, stop = StopButton.Asking)
    InputBar(samples.unbroken, {}, {}, samples.placeholder)
    InputBar("", {}, {}, samples.offlinePlaceholder, enabled = false)
    JackTopBar(
        samples.longSessionName,
        ConnectionStatus.Connected,
        windowInsets = NoInsets,
        actions = { InlineIcon(JackIcons.More, description = null, tint = JackColors.Text) },
    )
    JackTextField("", {}, samples.nameLabel, hint = samples.nameHint)
    JackTextField(samples.longSessionName, {}, samples.nameLabel, error = samples.nameError)
    JackTextField(samples.sessionName, {}, samples.nameLabel, enabled = false)
}

@Composable
private fun ButtonsPage(samples: Samples) {
    val wide = Modifier.fillMaxWidth()
    JackButton(samples.scan, {}, wide)
    JackButton(samples.scan, {})
    JackButton(samples.scan, {}, wide, enabled = false)
    JackButton(samples.approve, {}, wide, kind = ButtonKind.Approve)
    JackButton(samples.deny, {}, wide, kind = ButtonKind.Deny)
    JackButton(samples.longButton, {}, wide)
    DecisionButtons(samples.deny, {}, samples.approve, {})
    DecisionButtons(samples.deny, {}, samples.approve, {}, approveEnabled = false)
    DecisionButtons(samples.denyLong, {}, samples.approveLong, {})
}

@Composable
private fun RowsPage(samples: Samples) {
    ListRow(samples.project, {}, detail = samples.idle, selected = true)
    ListRow(samples.otherProject, {}, detail = samples.idle)
    ListRow(samples.otherProject, {})
    ListRow(samples.longSessionName, {}, detail = samples.longDetail, selected = true)
    ListRow(samples.unbroken, {}, detail = samples.longDetail)
    KeyDisplay(samples.inCode, MacKey, KeyOwner.Mac)
    KeyDisplay(samples.phoneKey, PhoneKey, KeyOwner.Phone)
    KeyDisplay(samples.onNetwork, MacKey, KeyOwner.Mac, match = KeyMatch.Matches)
    KeyDisplay(samples.onNetwork, PhoneKey, KeyOwner.Mac, match = KeyMatch.Differs)
}

@Composable
private fun QuestionSheet(samples: Samples, command: String, deny: String, approve: String) {
    JackSheet(
        visible = true,
        title = samples.question,
        onDismiss = {},
        actions = { DecisionButtons(deny, {}, approve, {}) },
    ) {
        CodeBlock(command)
    }
}
