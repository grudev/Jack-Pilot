package dev.jackpilot.android.ui.components

import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.core.MutableTransitionState
import androidx.compose.animation.core.animate
import androidx.compose.animation.core.rememberTransition
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.slideInVertically
import androidx.compose.animation.slideOutVertically
import androidx.compose.foundation.background
import androidx.compose.foundation.gestures.DraggableState
import androidx.compose.foundation.gestures.Orientation
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.gestures.draggable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.WindowInsetsSides
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.only
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawing
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyListScope
import androidx.compose.foundation.lazy.LazyListState
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.Stable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.input.nestedscroll.NestedScrollConnection
import androidx.compose.ui.input.nestedscroll.NestedScrollSource
import androidx.compose.ui.input.nestedscroll.nestedScroll
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.paneTitle
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.tooling.preview.Preview
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.Velocity
import androidx.compose.ui.unit.dp
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties
import androidx.compose.ui.window.DialogWindowProvider
import androidx.compose.ui.window.SecureFlagPolicy
import dev.jackpilot.android.ui.theme.JackColors
import dev.jackpilot.android.ui.theme.JackMotion
import dev.jackpilot.android.ui.theme.JackPairs
import dev.jackpilot.android.ui.theme.JackPilotTheme
import dev.jackpilot.android.ui.theme.JackShapes
import dev.jackpilot.android.ui.theme.JackType
import dev.jackpilot.android.ui.theme.LocalJackMotion
import kotlin.math.roundToInt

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

/** How a sheet lies, for one that has to know what was on the screen. */
@Stable
class SheetLook(val list: LazyListState = LazyListState()) {
    /** It has come up, and nothing moves or holds it. */
    val isStill: Boolean get() = isUp && pulled == 0f

    internal var isUp by mutableStateOf(false)

    /** How far a finger has moved it down, in pixels. */
    internal var pulled by mutableFloatStateOf(0f)
}

/**
 * A [JackSheet] for a long text: it lays out only the items that are in view. [actions] stay in
 * view.
 *
 * @param isProtected keeps screenshots, and other apps' windows, away from this one
 * @param look also lets a swipe down close the sheet, which calls [onDismiss] too
 */
@Composable
fun JackListSheet(
    visible: Boolean,
    title: String,
    onDismiss: () -> Unit,
    actions: @Composable () -> Unit,
    isProtected: Boolean = false,
    look: SheetLook? = null,
    content: LazyListScope.() -> Unit,
) {
    val list = look?.list ?: rememberLazyListState()
    SheetFrame(visible, title, onDismiss, isProtected, look) { modifier ->
        Column(
            modifier = modifier.padding(start = 17.dp, end = 17.dp, top = 20.dp, bottom = 22.dp),
            verticalArrangement = Arrangement.spacedBy(14.dp),
        ) {
            LazyColumn(Modifier.weight(1f, fill = false), list) {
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
    isProtected: Boolean = false,
    look: SheetLook? = null,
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
            // From here, because then the window has it before it is shown.
            securePolicy = if (isProtected) SecureFlagPolicy.SecureOn else SecureFlagPolicy.Inherit,
        ),
    ) {
        LeaveDimmingAndMotionToUs()
        if (isProtected) KeepOthersOff()
        val isUp = state.isIdle && state.currentState
        SideEffect { look?.isUp = isUp }
        val swipe = look?.let { rememberSwipe(it) { dismiss() } }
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
                        .then(if (swipe == null) Modifier else Modifier.follow(swipe))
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

/**
 * No other app's window over this one, and no touch that came through one. It ends with the window,
 * which the sheet has for itself. Without a window nothing could be protected, so that is an error.
 */
@Composable
private fun KeepOthersOff() {
    val window = checkNotNull((LocalView.current.parent as? DialogWindowProvider)?.window)
    SideEffect {
        window.setHideOverlayWindows(true)
        // On the outermost view: Compose's own one doesn't look at it.
        window.decorView.filterTouchesWhenObscured = true
    }
}

/** How far down a sheet has to be moved to close. */
private val FAR = 72.dp

@Composable
private fun rememberSwipe(look: SheetLook, onFar: () -> Unit): Swipe {
    val far = with(LocalDensity.current) { FAR.toPx() }
    val motion = LocalJackMotion.current
    val close by rememberUpdatedState(onFar)
    return remember(look, far, motion) { Swipe(look, far, motion) { close() } }
}

private fun Modifier.follow(swipe: Swipe): Modifier = this
    .offset { IntOffset(0, swipe.look.pulled.roundToInt()) }
    .nestedScroll(swipe)
    .draggable(swipe.dragged, Orientation.Vertical, onDragStopped = { swipe.letGo() })

/** The sheet follows a finger down: on what doesn't scroll, or once the list is at its top. */
private class Swipe(
    val look: SheetLook,
    private val far: Float,
    private val motion: JackMotion,
    private val onFar: () -> Unit,
) : NestedScrollConnection {
    val dragged = DraggableState(::move)

    private fun move(by: Float) {
        look.pulled = (look.pulled + by).coerceAtLeast(0f)
    }

    suspend fun letGo() {
        if (look.pulled > far) return onFar()
        animate(look.pulled, 0f, animationSpec = motion.move()) { value, _ -> look.pulled = value }
    }

    /** Back up first moves the sheet, and only then the list. */
    override fun onPreScroll(available: Offset, source: NestedScrollSource): Offset {
        if (look.pulled == 0f || available.y >= 0f) return Offset.Zero
        val used = maxOf(available.y, -look.pulled)
        move(used)
        return Offset(0f, used)
    }

    override fun onPostScroll(
        consumed: Offset,
        available: Offset,
        source: NestedScrollSource,
    ): Offset {
        if (source != NestedScrollSource.UserInput || available.y <= 0f) return Offset.Zero
        move(available.y)
        return Offset(0f, available.y)
    }

    override suspend fun onPreFling(available: Velocity): Velocity {
        if (look.pulled == 0f) return Velocity.Zero
        letGo()
        return available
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
