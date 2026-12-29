package dev.jackpilot.android.chat

import androidx.activity.ComponentActivity
import androidx.activity.compose.LocalActivity
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.WindowInsetsSides
import androidx.compose.foundation.layout.asPaddingValues
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.only
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawing
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.snapshotFlow
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalLayoutDirection
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.unit.dp
import androidx.lifecycle.ViewModelProvider
import dev.jackpilot.android.R
import dev.jackpilot.android.approval.ApprovalSheet
import dev.jackpilot.android.nav.Goal
import dev.jackpilot.android.service.Connection
import dev.jackpilot.android.ui.components.ConnectionBanner
import dev.jackpilot.android.ui.components.JackButton
import dev.jackpilot.android.ui.components.JackTopBar
import dev.jackpilot.android.ui.components.shown
import dev.jackpilot.android.ui.components.statusOf
import dev.jackpilot.android.ui.theme.JackColors
import dev.jackpilot.android.ui.theme.JackType
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch

/** Past the end of any row: the list stops at its own end. */
private const val FAR = Int.MAX_VALUE / 2

/** The longest that the list waits for the history before it shows what is there. */
private const val LONGEST_LOADING_MS = 2_000L

/** How long to wait before the chat is asked for again, while the phone's key loads. */
private const val AGAIN_MS = 500L

@Composable
internal fun ChatScreen(
    session: String,
    name: String,
    onAddress: () -> Unit,
    onBack: () -> Unit,
    goal: Goal? = null,
    onGoal: () -> Unit = {},
) {
    val activity = LocalActivity.current as ComponentActivity
    val holder = remember(activity) { ViewModelProvider(activity)[ChatHolder::class.java] }
    val model = remember(holder, session) { holder.chat(session) }
    DisposableEffect(model) {
        onDispose { if (!activity.isChangingConfigurations) holder.leave(model) }
    }
    LaunchedEffect(model, goal) {
        if (goal?.session != session) return@LaunchedEffect
        model.goTo(goal.seq)
        onGoal()
    }
    val connection = Connection.state
    val link = model.session?.link
    LaunchedEffect(model, connection, link) {
        while (model.needsSession(connection)) {
            val opened = Connection.openSession(session, name)
            if (opened != null) model.attach(opened) else delay(AGAIN_MS)
        }
    }
    Column(
        Modifier
            .fillMaxSize()
            .background(JackColors.Screen),
    ) {
        val title = shown(name).ifEmpty { stringResource(R.string.chat_title) }
        val state = link ?: connection
        JackTopBar(title, statusOf(state), onBack = onBack)
        if (model.isRemoved) {
            Removed(onBack)
        } else {
            // Together they get what the field leaves, so the banner never pushes it out of view.
            Column(Modifier.weight(1f)) {
                Connection.causeOf(state)?.let {
                    Box(Modifier.verticalScroll(rememberScrollState())) {
                        ConnectionBanner(it, Modifier.padding(listPadding()), onAddress)
                    }
                }
                History(model, Modifier.weight(1f))
            }
            Writing(model)
        }
    }
    DetailSheet(model)
    // After the other one, so that it is above it.
    if (!model.isRemoved) ApprovalSheet(model.approval)
}

/** As wide as the top bar's own padding, and clear of what is at the sides of the screen. */
@Composable
private fun listPadding(): PaddingValues {
    val sides = WindowInsets.safeDrawing.only(WindowInsetsSides.Horizontal).asPaddingValues()
    val direction = LocalLayoutDirection.current
    return PaddingValues(
        start = sides.calculateLeftPadding(direction) + 14.dp,
        end = sides.calculateRightPadding(direction) + 14.dp,
        top = 12.dp,
        bottom = 12.dp,
    )
}

@Composable
private fun History(model: ChatModel, modifier: Modifier) {
    val caughtUp = model.session?.isCaughtUp == true
    LaunchedEffect(model, model.session) {
        delay(LONGEST_LOADING_MS)
        model.reveal()
    }
    LaunchedEffect(model, caughtUp) { if (caughtUp) model.reveal() }
    Box(modifier.fillMaxWidth()) {
        if (model.isLoading) {
            Text(
                stringResource(R.string.chat_loading),
                Modifier.align(Alignment.Center),
                color = JackColors.SecondaryText,
                style = JackType.Body,
            )
        } else {
            Rows(model)
        }
    }
}

@Composable
private fun Rows(model: ChatModel) {
    val items = model.items
    // Already at the end in the first frame, or the top of the chat is seen before the jump.
    val list = rememberLazyListState(
        initialFirstVisibleItemIndex = model.startAt,
        initialFirstVisibleItemScrollOffset = if (model.follows) FAR else 0,
    )
    LaunchedEffect(model, list) {
        snapshotFlow {
            Place(
                list.firstVisibleItemIndex,
                list.firstVisibleItemScrollOffset,
                atEnd = !list.canScrollForward,
                isMoving = list.isScrollInProgress,
            )
        }.collect { model.listAt(it.item, it.offset, it.atEnd, it.isMoving) }
    }
    val caughtUp = model.session?.isCaughtUp == true
    val scope = rememberCoroutineScope()
    LaunchedEffect(items, caughtUp, model.goal) {
        // Not in here: the goal is gone once it is taken, and that ends this effect.
        model.takeGoal()?.let { at -> scope.launch { list.scrollToItem(at) } }
    }
    // Also when the keyboard makes the list shorter.
    val height by remember(list) { derivedStateOf { list.layoutInfo.viewportSize.height } }
    // And when a movement is over, for the rows that came during it.
    val isMoving = list.isScrollInProgress
    LaunchedEffect(items, height, model.follows, isMoving) {
        if (model.itemsChanged() && items.isNotEmpty() && !isMoving) {
            list.scrollToItem(items.lastIndex, FAR)
            model.reachedEnd()
        }
    }
    Box(Modifier.fillMaxSize()) {
        LazyColumn(
            state = list,
            modifier = Modifier.fillMaxSize(),
            contentPadding = listPadding(),
            verticalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            items(items, key = { it.key }, contentType = { contentType(it) }) {
                ItemRow(model, it)
            }
        }
        if (!model.follows && model.hasNew) {
            JackButton(
                stringResource(R.string.chat_new_messages),
                model::toEnd,
                Modifier
                    .align(Alignment.BottomCenter)
                    .padding(bottom = 8.dp),
            )
        }
    }
}

private data class Place(val item: Int, val offset: Int, val atEnd: Boolean, val isMoving: Boolean)

private fun contentType(item: ChatItem): Any =
    if (item is ChatItem.Said) item.who else item.javaClass

@Composable
private fun Removed(onBack: () -> Unit) {
    Column(
        Modifier
            .fillMaxWidth()
            .windowInsetsPadding(WindowInsets.safeDrawing.only(WindowInsetsSides.Horizontal))
            .padding(horizontal = 14.dp, vertical = 16.dp),
        verticalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        Text(
            stringResource(R.string.chat_removed),
            color = JackColors.Text,
            style = JackType.Body,
        )
        JackButton(stringResource(R.string.action_back), onBack)
    }
}
