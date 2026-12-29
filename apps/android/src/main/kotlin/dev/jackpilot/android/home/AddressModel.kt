package dev.jackpilot.android.home

import androidx.annotation.StringRes
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.lifecycle.ViewModel
import dev.jackpilot.android.BuildConfig
import dev.jackpilot.android.R
import dev.jackpilot.core.parseIpAddress
import dev.jackpilot.core.session.TriedAddress
import dev.jackpilot.core.session.isPrivate
import java.net.InetAddress

/**
 * Another address for the Mac, typed by hand. It lives on through a rotation, as a try does. Main
 * thread only.
 *
 * @param attempt calls back once, on the main thread. No screen may be there to see a connection.
 */
class AddressModel internal constructor(
    private val allowLoopback: Boolean = BuildConfig.DEBUG,
    private val attempt: (InetAddress, (TriedAddress) -> Unit) -> Unit,
) : ViewModel() {
    internal var isOpen by mutableStateOf(false)
        private set
    internal var text by mutableStateOf("")
        private set
    internal var isTrying by mutableStateOf(false)
        private set

    /** Why it did not work. */
    @get:StringRes
    internal var problem by mutableStateOf<Int?>(null)
        private set

    /** Tells the answer to the latest try from a late one. */
    private var latest: Any? = null

    fun open() {
        isOpen = true
    }

    fun dismiss() {
        isOpen = false
    }

    internal fun type(new: String) {
        if (isTrying) return
        text = new
        problem = null
    }

    internal fun go() {
        if (isTrying) return
        val address = parseIpAddress(text.trim())
        problem = when {
            address == null -> R.string.address_not_one
            !isPrivate(address, allowLoopback) -> R.string.address_not_private
            else -> null
        }
        if (address == null || problem != null) return
        isTrying = true
        val mine = Any()
        latest = mine
        attempt(address) { if (latest === mine) ended(it) }
    }

    private fun ended(result: TriedAddress) {
        isTrying = false
        problem = when (result) {
            TriedAddress.Kept, TriedAddress.FoundElsewhere -> return done()
            TriedAddress.AnotherKey -> R.string.address_another_key
            TriedAddress.NoAnswer -> R.string.address_no_answer
            TriedAddress.NotTried -> R.string.address_not_tried
        }
        // The person may have closed the sheet meanwhile, and has to know this all the same.
        if (result == TriedAddress.AnotherKey) isOpen = true
    }

    /** There is a connection, or no Mac any more. */
    fun done() {
        latest = null
        isTrying = false
        isOpen = false
        text = ""
        problem = null
    }
}
