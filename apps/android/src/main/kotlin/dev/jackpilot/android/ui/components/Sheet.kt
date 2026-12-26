package dev.jackpilot.android.ui.components

import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.core.MutableTransitionState
import androidx.compose.animation.core.rememberTransition
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.slideInVertically
import androidx.compose.animation.slideOutVertically
import androidx.compose.foundation.background
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.WindowInsetsSides
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.only
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawing
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyListScope
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.paneTitle
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.tooling.preview.Preview
import androidx.compose.ui.unit.dp
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties
import androidx.compose.ui.window.DialogWindowProvider
import dev.jackpilot.android.ui.theme.JackColors
import dev.jackpilot.android.ui.theme.JackPairs
import dev.jackpilot.android.ui.theme.JackPilotTheme
import dev.jackpilot.android.ui.theme.JackShapes
import dev.jackpilot.android.ui.theme.JackType
import dev.jackpilot.android.ui.theme.LocalJackMotion

/**
 * A question that covers the screen below it. The back gesture and a tap outside call [onDismiss],
 * which must never count as a yes. [content] is still drawn while the sheet moves away.
 */
@Composable
fun JackSheet(
    visible: Boolean,
    title: String,
    onDismiss: () -> Unit,
    actions: @Composable () -> Unit,
    content: @Composable ColumnScope.() -> Unit,
) {
    SheetFrame(visible, title, onDismiss) { modifier ->
        SheetBody(title = title, actions = actions, modifier = modifier, content = content)
    }
}

/**
 * A [JackSheet] for a long text: it lays out only the items that are in view. [actions] stay in
 * view.
 */
@Composable
fun JackListSheet(
    visible: Boolean,
    title: String,
    onDismiss: () -> Unit,
    actions: @Composable () -> Unit,
    content: LazyListScope.() -> Unit,
) {
    SheetFrame(visible, title, onDismiss) { modifier ->
        Column(
            modifier = modifier.padding(start = 17.dp, end = 17.dp, top = 20.dp, bottom = 22.dp),
            verticalArrangement = Arrangement.spacedBy(14.dp),
        ) {
            LazyColumn(Modifier.weight(1f, fill = false)) {
                item { SheetTitle(title) }
                content()
            }
            actions()
        }
    }
}

/** The window, the scrim and the movement of a sheet. */
@Composable
private fun SheetFrame(
    visible: Boolean,
    title: String,
    onDismiss: () -> Unit,
    body: @Composable (Modifier) -> Unit,
) {
    val state = remember { MutableTransitionState(false) }
    state.targetState = visible
    if (!state.currentState && !state.targetState) return

    val motion = LocalJackMotion.current
    val dismiss by rememberUpdatedState(onDismiss)
    Dialog(
        onDismissRequest = onDismiss,
        properties = DialogProperties(
            usePlatformDefaultWidth = false,
            decorFitsSystemWindows = false,
        ),
    ) {
        LeaveDimmingAndMotionToUs()
        val transition = rememberTransition(state, label = "sheet")
        Box(Modifier.fillMaxSize(), contentAlignment = Alignment.BottomCenter) {
            transition.AnimatedVisibility(
                visible = { it },
                enter = fadeIn(motion.fade()),
                exit = fadeOut(motion.fade()),
            ) {
                Box(
                    Modifier
                        .fillMaxSize()
                        .background(JackColors.Scrim)
                        .pointerInput(Unit) { detectTapGestures { dismiss() } },
                )
            }
            transition.AnimatedVisibility(
                visible = { it },
                modifier = Modifier.windowInsetsPadding(
                    WindowInsets.safeDrawing.only(
                        WindowInsetsSides.Top + WindowInsetsSides.Horizontal,
                    ),
                ),
                enter = slideInVertically(motion.move()) { it },
                exit = slideOutVertically(motion.move()) { it },
            ) {
                Surface(
                    modifier = Modifier
                        .widthIn(max = 640.dp)
                        .fillMaxWidth()
                        .semantics { paneTitle = title },
                    shape = JackShapes.Sheet,
                    color = JackColors.Sheet,
                    contentColor = JackColors.Text,
                ) {
                    body(
                        Modifier.windowInsetsPadding(
                            WindowInsets.safeDrawing.only(WindowInsetsSides.Bottom),
                        ),
                    )
                }
            }
        }
    }
}

/** Android dims and fades dialogs by itself, which would play on top of our own motion. */
@Composable
private fun LeaveDimmingAndMotionToUs() {
    val window = (LocalView.current.parent as? DialogWindowProvider)?.window
    SideEffect {
        window?.setDimAmount(0f)
        window?.setWindowAnimations(0)
    }
}

/** The text scrolls when it is long; [actions] stay in view. */
@Composable
private fun SheetBody(
    title: String,
    actions: @Composable () -> Unit,
    modifier: Modifier = Modifier,
    content: @Composable ColumnScope.() -> Unit,
) {
    Column(
        modifier = modifier.padding(start = 17.dp, end = 17.dp, top = 20.dp, bottom = 22.dp),
        verticalArrangement = Arrangement.spacedBy(14.dp),
    ) {
        Column(
            modifier = Modifier
                .weight(1f, fill = false)
                .verticalScroll(rememberScrollState()),
            verticalArrangement = Arrangement.spacedBy(14.dp),
        ) {
            SheetTitle(title)
            content()
        }
        actions()
    }
}

@Composable
private fun SheetTitle(title: String) {
    Text(
        text = title,
        modifier = Modifier.semantics { heading() },
        color = JackColors.Text,
        style = JackType.SheetTitle,
    )
}

/** A command or other exact text. Long lines wrap, so nothing hides past the edge. */
@Composable
fun CodeBlock(text: String, modifier: Modifier = Modifier) {
    Text(
        text = text,
        modifier = modifier
            .fillMaxWidth()
            .background(JackPairs.Code.container, JackShapes.Code)
            .padding(13.dp),
        color = JackPairs.Code.content,
        style = JackType.Code,
    )
}

@Preview(showBackground = true, backgroundColor = 0xFF151A4A)
@Composable
private fun SheetPreview() {
    JackPilotTheme {
        Surface(color = JackColors.Sheet, shape = JackShapes.Sheet) {
            SheetBody(
                title = "Run this on your Mac?",
                actions = { DecisionButtons("Deny", {}, "Approve", {}) },
            ) {
                CodeBlock("cargo test --workspace")
            }
        }
    }
}
