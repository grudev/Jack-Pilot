package dev.jackpilot.android.ui

import dev.jackpilot.android.R
import dev.jackpilot.android.net.Cause
import dev.jackpilot.android.ui.components.AddressButton
import dev.jackpilot.android.ui.components.ConnectionStatus
import dev.jackpilot.android.ui.components.addressButton
import dev.jackpilot.android.ui.components.statusOf
import dev.jackpilot.android.ui.components.whyOff
import dev.jackpilot.android.ui.components.words
import dev.jackpilot.android.ui.theme.JackColors
import dev.jackpilot.core.session.LinkProblem
import dev.jackpilot.core.session.LinkState
import dev.jackpilot.core.session.OfflineReason
import java.io.File
import java.time.Duration
import javax.xml.parsers.DocumentBuilderFactory
import kotlin.test.Test
import kotlin.test.assertContains
import kotlin.test.assertEquals
import kotlin.test.assertNotEquals
import kotlin.test.assertNull
import kotlin.test.assertTrue

/** The words themselves, from the files that the app is built with. */
class ConnectionWordsTest {
    private val texts = File("src/main/res/values").listFiles().orEmpty()
        .filter { it.name.startsWith("strings") }
        .flatMap { file ->
            val list = DocumentBuilderFactory.newInstance().newDocumentBuilder().parse(file)
                .getElementsByTagName("string")
            List(list.length) { list.item(it) }
        }
        .associate { it.attributes.getNamedItem("name").nodeValue to it.textContent }

    private fun text(id: Int): String {
        val field = R.string::class.java.fields.single { it.getInt(null) == id }
        return texts.getValue(field.name)
    }

    @Test
    fun connection_each_cause_has_its_own_words() {
        val words = Cause.entries.associateWith { text(it.words) }
        assertEquals(Cause.entries.size, words.values.toSet().size, "$words")
        val begins = mapOf(
            Cause.NoNetwork to "No network.",
            Cause.VpnNeeded to "VPN needed.",
            Cause.MachineOffline to "Machine offline.",
            Cause.Removed to "This phone was removed.",
            Cause.UpdateNeeded to "Update needed.",
            Cause.AnotherComputer to "Another computer answered.",
        )
        for ((cause, start) in begins) assertTrue(words.getValue(cause).startsWith(start), "$cause")
        // What to do, and no more than is known.
        assertContains(words.getValue(Cause.VpnNeeded), "Turn on the VPN")
        assertContains(words.getValue(Cause.UpdateNeeded), "both sides")
        assertEquals("Your Mac doesn’t answer.", words[Cause.NoAnswer])

        // A sheet says it too, and has a word while no cause is known.
        val waiting = LinkState.Reconnecting(LinkProblem.Unreachable, Duration.ofSeconds(1))
        assertEquals(Cause.VpnNeeded.words, whyOff(waiting, Cause.VpnNeeded))
        assertEquals("Connecting to your Mac…", text(checkNotNull(whyOff(LinkState.Connecting, null))))
        assertNull(whyOff(LinkState.Live, null))
    }

    @Test
    fun connection_vpn_needed_offers_another_address_too() {
        val offers = Cause.entries.filter { it.addressButton != null }
            .associateWith { it.addressButton }
        // The quieter one, because the VPN comes first.
        val expected = mapOf(
            Cause.VpnNeeded to AddressButton.Quiet,
            Cause.MachineOffline to AddressButton.Main,
        )
        assertEquals(expected, offers)
        assertEquals(
            "VPN needed. None of this phone’s networks leads to an address that this app knows for " +
                "your Mac. Turn on the VPN that leads there.",
            text(Cause.VpnNeeded.words),
        )
    }

    @Test
    fun connection_the_three_states_have_words_and_colours() {
        val looks = ConnectionStatus.entries.map { Triple(it, text(it.label), it.color) }
        val expected = listOf(
            Triple(ConnectionStatus.Connected, "Connected", JackColors.Safe),
            Triple(ConnectionStatus.Reconnecting, "Reconnecting", JackColors.You),
            Triple(ConnectionStatus.Offline, "Offline", JackColors.Refused),
        )
        assertEquals(expected, looks)
        assertNotEquals(JackColors.Safe, JackColors.You)

        assertEquals(ConnectionStatus.Connected, statusOf(LinkState.Live))
        val goesOn = listOf(LinkState.Connecting, LinkState.Reconnecting(null, null)) +
            LinkProblem.entries.flatMap {
                listOf(
                    LinkState.Reconnecting(it, null),
                    LinkState.Reconnecting(it, Duration.ofSeconds(9)),
                )
            }
        for (state in goesOn) assertEquals(ConnectionStatus.Reconnecting, statusOf(state), "$state")
        val over = OfflineReason.entries.map { LinkState.Offline(it) } +
            listOf(LinkState.NotPaired, LinkState.WrongVersion)
        for (state in over) assertEquals(ConnectionStatus.Offline, statusOf(state), "$state")
    }
}
