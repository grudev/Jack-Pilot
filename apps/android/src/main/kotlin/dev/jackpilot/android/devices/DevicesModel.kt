package dev.jackpilot.android.devices

import androidx.annotation.StringRes
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import dev.jackpilot.android.R
import dev.jackpilot.android.service.Answer
import dev.jackpilot.android.ui.components.shown
import dev.jackpilot.core.Fingerprint
import dev.jackpilot.core.session.LinkState
import dev.jackpilot.core.wire.ControlOp
import dev.jackpilot.core.wire.ControlResult
import dev.jackpilot.core.wire.DeviceInfo
import dev.jackpilot.core.wire.ErrorCode
import java.time.Instant
import java.time.ZoneId
import java.time.format.DateTimeFormatter
import java.time.format.FormatStyle

/** As much of the Mac's own words as the screen shows. */
private const val LONGEST_MESSAGE = 200

/** One line about a device. [value] goes into the [text]. */
internal data class Detail(@StringRes val text: Int, val value: String? = null)

/** A device as the screen shows it. [name] is safe to show. */
internal data class DeviceRow(
    val fingerprint: Fingerprint,
    val name: String,
    val isThis: Boolean,
    val details: List<Detail>,
) {
    val short: String get() = fingerprint.short
}

/** What did not work, or what became of a removal. */
internal sealed interface DevicesNotice {
    data class Ours(@StringRes val text: Int, val device: String? = null) : DevicesNotice

    data class FromMac(val text: String) : DevicesNotice
}

/**
 * The devices screen: who is paired with the Mac, and removing one of them. Nothing is removed
 * without a fresh yes from the user, and nothing is sent twice or later. It lives as long as the
 * screen is shown. Main thread only.
 *
 * @param request calls back once, on the main thread
 */
internal class DevicesModel(
    private val request: (ControlOp, (Answer) -> Unit) -> Unit,
    private val unlock: Unlock,
    private val zone: () -> ZoneId = ZoneId::systemDefault,
) {
    var isLive by mutableStateOf(false)
        private set

    /** Null until the Mac has said. */
    private var list by mutableStateOf<List<DeviceInfo>?>(null)

    /** In the Mac's order, the oldest pairing first. */
    val devices: List<DeviceRow>?
        get() = list?.distinctBy { it.fingerprint }?.map(::row)

    /** The device in the sheet, as it was when the user tapped it. */
    var chosen by mutableStateOf<DeviceRow?>(null)
        private set

    /** The phone can't ask who is using it. */
    var needsScreenLock by mutableStateOf(false)
        private set

    /** The device whose removal the Mac has been asked for. One at a time. */
    var removing by mutableStateOf<Fingerprint?>(null)
        private set

    var notice by mutableStateOf<DevicesNotice?>(null)
        private set

    /** The question that is open. An answer to any other one counts for nothing. */
    private var question: Question? = null

    private class Question {
        var takeBack: () -> Unit = {}
    }

    /** A removal whose answer got lost. The first list that is asked for after [after] says more. */
    private class Lost(val device: DeviceRow, val after: Int)

    private var lost: Lost? = null
    private var asked = 0
    private var listed = 0

    /** The notice is about a list that did not come, and goes when one does. */
    private var isListNotice = false

    fun connection(state: LinkState) {
        val wasLive = isLive
        isLive = state == LinkState.Live
        if (isLive && !wasLive) refresh()
    }

    /** The old list stays until the new one comes. */
    fun refresh() {
        if (!isLive) return
        val turn = ++asked
        request(ControlOp.ListDevices) { answer ->
            val result = (answer as? Answer.Result)?.result
            if (result is ControlResult.Devices && turn > listed) {
                listed = turn
                list = result.devices
                if (isListNotice) tell(null)
                sayWhatBecameOf(turn)
            }
            if (result is ControlResult.Error) {
                tell(fromMac(result))
                isListNotice = true
            }
        }
    }

    fun choose(device: DeviceRow) {
        if (!isLive || removing != null) return
        withdraw()
        tell(null)
        lost = null
        needsScreenLock = false
        chosen = device
    }

    /** Closes the sheet, which is never a yes. */
    fun dismiss() {
        withdraw()
        chosen = null
    }

    /** Takes an open question back: the screen is left, or not in front any more. */
    fun withdraw() {
        val open = question ?: return
        question = null
        open.takeBack()
    }

    /** The user wants the chosen device removed. Now Android has to agree that it is the user. */
    fun remove() {
        val target = chosen ?: return
        if (!isLive || question != null || removing != null) return
        needsScreenLock = !unlock.hasScreenLock
        if (needsScreenLock) return
        val mine = Question()
        question = mine
        mine.takeBack = unlock.ask(target) { step ->
            if (question !== mine || step == UnlockStep.Failed) return@ask
            question = null
            if (step == UnlockStep.Succeeded) send(target)
        }
    }

    private fun send(target: DeviceRow) {
        chosen = null
        if (!isLive) {
            tell(DevicesNotice.Ours(R.string.devices_not_sent))
            return
        }
        removing = target.fingerprint
        request(ControlOp.RevokeDevice(target.fingerprint)) { answer ->
            removing = null
            answered(target, answer)
        }
    }

    private fun answered(target: DeviceRow, answer: Answer) {
        if (answer == Answer.NotSent) {
            tell(DevicesNotice.Ours(R.string.devices_not_sent))
            return
        }
        when (val result = (answer as? Answer.Result)?.result) {
            // For this phone, the connection ends now and the pairing screens follow.
            ControlResult.Revoked -> if (!target.isThis) refresh()
            is ControlResult.Error -> {
                tell(
                    if (result.code == ErrorCode.NO_SUCH_DEVICE) {
                        DevicesNotice.Ours(R.string.devices_gone_already)
                    } else {
                        fromMac(result)
                    },
                )
                refresh()
            }
            // No answer that can be read. A removed phone learns it from the next connection.
            else -> if (!target.isThis) {
                tell(DevicesNotice.Ours(R.string.devices_unknown))
                lost = Lost(target, asked)
                refresh()
            }
        }
    }

    private fun sayWhatBecameOf(turn: Int) {
        val (device, after) = lost?.let { it.device to it.after } ?: return
        if (turn <= after) return
        lost = null
        val isThere = list.orEmpty().any { it.fingerprint == device.fingerprint }
        tell(
            DevicesNotice.Ours(
                if (isThere) R.string.devices_unknown_there else R.string.devices_unknown_gone,
                "${device.name} (${device.short})",
            ),
        )
    }

    fun closeNotice() = tell(null)

    private fun tell(new: DevicesNotice?) {
        notice = new
        isListNotice = false
    }

    private fun fromMac(error: ControlResult.Error) =
        DevicesNotice.FromMac(shown(error.message, LONGEST_MESSAGE))

    private fun row(device: DeviceInfo): DeviceRow {
        val name = shown(device.name)
        return DeviceRow(
            device.fingerprint,
            name,
            device.thisDevice,
            listOfNotNull(
                Detail(R.string.devices_this_phone).takeIf { device.thisDevice },
                Detail(R.string.devices_connected).takeIf { device.connected },
                Detail(R.string.devices_paired, date(device.pairedAt)),
                device.lastSeen?.let { Detail(R.string.devices_last_connected, dateAndTime(it)) }
                    ?: Detail(R.string.devices_never_connected),
            ),
        )
    }

    private fun date(millis: Long) =
        DateTimeFormatter.ofLocalizedDate(FormatStyle.MEDIUM).format(at(millis))

    private fun dateAndTime(millis: Long) =
        DateTimeFormatter.ofLocalizedDateTime(FormatStyle.MEDIUM, FormatStyle.SHORT)
            .format(at(millis))

    private fun at(millis: Long) = Instant.ofEpochMilli(millis).atZone(zone())
}
