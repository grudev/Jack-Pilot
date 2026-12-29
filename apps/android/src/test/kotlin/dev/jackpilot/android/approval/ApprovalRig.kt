package dev.jackpilot.android.approval

import android.hardware.biometrics.BiometricManager
import dev.jackpilot.core.session.OpenRequests
import dev.jackpilot.core.session.ReplyResult
import dev.jackpilot.core.wire.Decision
import dev.jackpilot.core.wire.PendingRequest
import dev.jackpilot.core.wire.PermissionRequest
import dev.jackpilot.core.wire.Question
import dev.jackpilot.core.wire.QuestionOption
import dev.jackpilot.core.wire.QuestionRequest
import kotlinx.serialization.json.Json

/** Notes what goes to the Mac, and says what a test wants the Mac to say. */
internal class FakeLine : RequestLine {
    override var onRequest: ((RequestNews) -> Unit)? = null
    val decisions = mutableListOf<Pair<PermissionRequest, Decision>>()
    val answers = mutableListOf<Pair<String, Map<String, List<String>>>>()
    val declined = mutableListOf<String>()

    override fun answer(request: PermissionRequest, decision: Decision) {
        decisions += request to decision
    }

    override fun answer(request: QuestionRequest, answers: Map<String, List<String>>) {
        this.answers += request.requestId to answers
    }

    override fun decline(request: QuestionRequest) {
        declined += request.requestId
    }

    fun say(news: RequestNews) = checkNotNull(onRequest).invoke(news)

    fun open(vararg requests: PendingRequest, answerable: Boolean = true) =
        say(RequestNews.Open(OpenRequests(requests.toList(), answerable)))

    fun closed(id: String, by: String) = say(RequestNews.Closed(id, by))
    fun reply(id: String, result: ReplyResult) = say(RequestNews.Reply(id, result))
}

/** Android's question, whose callbacks a test holds back and calls as late as it likes. */
internal class FakePrompt : YesPrompt {
    override var biometrics = BiometricManager.BIOMETRIC_SUCCESS
    override var hasScreenLock = true
    val asked = mutableListOf<Asked>()

    class Asked(val question: YesQuestion, val lock: YesLock, val step: (YesStep) -> Unit) {
        var isTakenBack = false
    }

    override fun ask(
        question: YesQuestion,
        lock: YesLock,
        onStep: (YesStep) -> Unit,
    ): () -> Unit {
        val one = Asked(question, lock, onStep)
        asked += one
        return { one.isTakenBack = true }
    }
}

/** One phone in front of a person: the model, a clock, and what the screen tells the model. */
internal class ApprovalRig {
    var clock = 10_000L
    val line = FakeLine()
    val prompt = FakePrompt()
    val model = newModel()

    fun newModel() = ApprovalModel { clock }.apply { attach(line) }

    /** The sheet that is there now, on the screen for long enough. */
    fun sheet(of: ApprovalModel = model): OpenRequest {
        val open = checkNotNull(of.sheet)
        of.shown(open)
        clock += DEAF_MS
        return open
    }

    fun seeTheEnd(open: OpenRequest, of: ApprovalModel = model) = of.looked(open, AtTheEnd)

    /** Up to Android's question, which is returned. */
    fun askForYes(open: OpenRequest = sheet()): FakePrompt.Asked {
        seeTheEnd(open)
        val before = prompt.asked.size
        model.approve(open, prompt)
        check(prompt.asked.size == before + 1) { "Android was not asked" }
        return prompt.asked.last()
    }
}

/** The last item, wholly in view, on a sheet that lies still. */
internal val AtTheEnd =
    SheetPlace(isStill = true, isLast = true, top = 700, bottom = 740, viewTop = 0, viewBottom = 740)

internal fun permission(
    id: String,
    input: String = """{"command":"cargo test --workspace"}""",
    tool: String = "Bash",
    reason: String = "Bash commands need approval.",
) = PermissionRequest(id, tool, Json.parseToJsonElement(input), reason, 120_000, 41, 1_700_000_000_041)

internal fun questions(id: String, vararg questions: Question) =
    QuestionRequest(id, 120_000, 42, questions.toList())

internal fun question(id: String, multiSelect: Boolean, vararg labels: String) = Question(
    id,
    "Header $id",
    "Question $id?",
    multiSelect,
    labels.map { QuestionOption(it, "About $it") },
)
