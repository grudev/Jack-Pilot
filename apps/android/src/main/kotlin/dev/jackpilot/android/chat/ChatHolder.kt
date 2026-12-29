package dev.jackpilot.android.chat

import androidx.lifecycle.ViewModel
import dev.jackpilot.android.service.Connection

/**
 * Keeps the open chat through a rotation. Closing it for one would turn the prompts that wait into
 * ones from an earlier opening.
 */
internal class ChatHolder : ViewModel() {
    private var model: ChatModel? = null

    fun chat(session: String): ChatModel {
        model?.takeIf { it.id == session }?.let { return it }
        leave()
        return ChatModel(session, Connection::request).also { model = it }
    }

    fun leave() {
        model?.close()
        model = null
    }

    /** Not if another one is open by now: a tap on a notification leads from chat to chat. */
    fun leave(left: ChatModel) {
        if (model === left) leave()
    }

    override fun onCleared() = leave()
}
