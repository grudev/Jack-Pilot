package dev.jackpilot.core.session

import dev.jackpilot.core.PROTO
import dev.jackpilot.core.PairingCode
import dev.jackpilot.core.wire.ControlEvent
import dev.jackpilot.core.wire.ControlHello
import dev.jackpilot.core.wire.ControlLink
import dev.jackpilot.core.wire.ControlOp
import dev.jackpilot.core.wire.ControlReply
import dev.jackpilot.core.wire.ControlResult
import dev.jackpilot.core.wire.ErrorCode
import dev.jackpilot.core.wire.PushInfo
import java.time.Duration
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue

class MacClientTest {
    private fun Setup.controlSockets() = network.of("/control")

    private fun Setup.controlSends(text: String) {
        controlSockets().last { !it.isOver }.toPhone += text
        network.settle()
    }

    @Test
    fun session_a_wrong_key_is_never_used() {
        // The transport refuses the stranger, or reports it as open, or as saying no to our key.
        val answers = listOf<(Socket) -> Unit>(
            { it.breaks(TransportProblem.WrongKey) },
            { it.opens(key("a stranger")) },
            { it.breaks(TransportProblem.KeyRefused(key("a stranger"))) },
        )
        for (strangerAnswers in answers) {
            val setup = Setup(automatic = false)
            val (network, app) = setup.network to setup.app
            network.hosts[setup.vpn] = network.macKey
            val client = setup.client(setup.lan, setup.vpn)
            client.follow("s1", SavedSession(), setup.screen)
            setup.daemon.write("hello")
            client.start()
            network.settle()
            // The stranger has the address in the LAN now, and is faster on every connection.
            val (strangers, others) = network.sockets.partition { it.address == setup.lan }
            assertEquals(listOf(2, 2), listOf(strangers.size, others.size))
            strangers.forEach(strangerAnswers)
            network.settle()
            network.hosts.remove(setup.lan)
            network.isAutomatic = true
            network.settle()

            assertEquals(LinkState.Live, app.states.last())
            assertEquals(1, setup.screen.history.size)
            assertTrue(strangers.all { it.isOver && it.sent.isEmpty() }, "the stranger got something")
            assertEquals(listOf(setup.lan, setup.lan), app.wrongKeys)
        }
    }

    @Test
    fun session_what_the_mac_says_about_push_comes_with_each_connection() {
        val setup = Setup()
        setup.start()
        val push = PushInfo("https://ntfy.example.internal", registered = false)
        setup.network.push = push
        setup.network.breakAll()
        setup.network.settle()
        setup.timePasses()
        // Live by then, so that the app can answer with a request.
        val expected = listOf<Pair<PushInfo?, LinkState>>(null to LinkState.Live, push to LinkState.Live)
        assertEquals(expected, setup.app.pushes)
    }

    @Test
    fun session_a_stranger_alone_is_tried_again_later() {
        val setup = Setup()
        setup.network.hosts[setup.lan] = key("a stranger")
        setup.start()
        val waiting = LinkState.Reconnecting(LinkProblem.WrongKey, Duration.ofSeconds(1))
        assertEquals(waiting, setup.app.states.last())
        assertTrue(setup.network.sockets.all { it.sent.isEmpty() })
        setup.network.hosts[setup.lan] = setup.network.macKey
        setup.timePasses()
        setup.timePasses()
        assertEquals(LinkState.Live, setup.app.states.last())
    }

    @Test
    fun session_moves_to_a_second_address_without_pairing_again() {
        val setup = Setup()
        setup.network.announced = listOf(setup.lan, setup.vpn)
        repeat(2) { setup.daemon.write("$it") }
        setup.start()
        val book = AddressBook(listOf(setup.lan), listOf(setup.lan, setup.vpn))
        assertEquals(listOf(book), setup.app.books)

        // The phone leaves the LAN.
        setup.network.hosts.remove(setup.lan)
        setup.network.hosts[setup.vpn] = setup.network.macKey
        repeat(2) { setup.daemon.write("later $it") }
        setup.session.prompt("still there?")
        setup.network.breakAll()
        setup.network.settle()
        setup.timePasses()
        setup.timePasses()
        assertEquals(LinkState.Live, setup.app.states.last())
        assertEquals(LinkState.Live, setup.screen.states.last())
        assertEquals(setOf(setup.vpn), setup.network.live.map { it.address }.toSet())
        assertEquals((1L..6).toList(), setup.screen.history.map { it.seq })
        assertEquals(listOf("still there?"), setup.daemon.delivered.map { it.text })
    }

    @Test
    fun session_the_first_address_is_kept_and_the_others_are_closed() {
        val setup = Setup(automatic = false)
        setup.client(setup.lan, setup.vpn).start()
        val (lan, vpn) = setup.network.sockets
        vpn.opens(setup.network.macKey)
        lan.opens(setup.network.macKey)
        setup.network.settle()
        assertEquals(listOf(true, false), listOf(lan.isOver, vpn.isOver))
        assertEquals(listOf(0, 1), listOf(lan.sent.size, vpn.sent.size))
    }

    @Test
    fun session_addresses_that_are_not_private_are_ignored() {
        val good = listOf("10.0.0.1", "172.16.0.1", "172.31.255.1", "192.168.1.1", "169.254.3.4", "100.64.0.1", "100.127.255.254", "fd00::1", "fc00::1")
        val bad = listOf(
            "192.0.2.10", "8.8.8.8", "172.15.0.1", "172.32.0.1", "192.169.0.1", "100.63.255.255", "100.128.0.1", "0.0.0.0",
            "255.255.255.255", "224.0.0.1", "2001:db8::1", "fe80::1", "::", "::ffff:10.0.0.1", "ff02::1",
        )
        val loopback = listOf("127.0.0.1", "::1").map(::address)
        val book = AddressBook(listOf(address("192.168.7.10")))
        val all = (bad + good).map(::address) + loopback
        assertEquals(good.map(::address), book.learn(all).announced)
        assertEquals(good.map(::address) + loopback, book.learn(all, allowLoopback = true).announced)

        // Nothing usable in it, so the last list stays.
        val known = book.learn(listOf(address("10.0.0.1")))
        assertEquals(known, known.learn(bad.map(::address)))
        assertEquals(known, known.learn(emptyList()))
        assertEquals(listOf("10.0.0.1", "192.168.7.10").map(::address), known.all)
    }

    @Test
    fun session_addresses_from_a_pairing_code_follow_the_same_rule() {
        fun code(addresses: String) = PairingCode.parse(
            "jackpilot://pair?v=1&f=${key("the Mac")}&s=AgICAgICAgICAgICAgICAg&a=$addresses&p=1&q=2&n=TWFj",
        )
        val mixed = code("192.0.2.10,127.0.0.1,192.168.7.10,::1,192.168.7.10")
        assertEquals(AddressBook(listOf(address("192.168.7.10"))), AddressBook.of(mixed))
        val withLoopback = listOf("127.0.0.1", "192.168.7.10", "::1").map(::address)
        assertEquals(AddressBook(withLoopback), AddressBook.of(mixed, allowLoopback = true))
        assertNull(AddressBook.of(code("192.0.2.10,127.0.0.1")))
    }

    @Test
    fun session_a_stored_address_book_comes_back_or_is_nothing() {
        val lan = address("192.168.7.10")
        val books = listOf(
            AddressBook(listOf(lan)),
            AddressBook(listOf(lan, address("fd00::1")), listOf(address("10.77.0.1"), lan)),
            AddressBook(listOf(lan), typed = address("fd00::2")),
            AddressBook(listOf(lan), listOf(lan), address("10.77.0.2")),
        )
        for (book in books) assertEquals(book, AddressBook.decode(book.encode()))
        // As the first version of the app stored it.
        val old = AddressBook(listOf(lan, address("fd00::1")))
        assertEquals(old, AddressBook.decode("192.168.7.10,fd00:0:0:0:0:0:0:1"))
        assertEquals("192.168.7.10;", AddressBook(listOf(lan)).encode())

        val unreadable = listOf(
            "", ";", "mac.local", "192.168.7.10,", "192.168.7.10;x", "192.168.7.10;;",
            "192.168.7.10;;10.77.0.1,10.77.0.2", "192.168.7.10;;10.77.0.1;",
        )
        for (text in unreadable) assertNull(AddressBook.decode(text), text)
        // The rule for private addresses holds here too.
        assertNull(AddressBook.decode("192.0.2.10,127.0.0.1;8.8.8.8"))
        assertEquals(AddressBook(listOf(lan)), AddressBook.decode("192.0.2.10,192.168.7.10;8.8.8.8"))
        assertNotNull(AddressBook.decode("127.0.0.1", allowLoopback = true))
        assertEquals(AddressBook(listOf(lan)), AddressBook.decode("192.168.7.10;;192.0.2.10"))
    }

    @Test
    fun session_a_typed_address_is_kept_only_with_the_right_key() {
        val new = address("192.168.7.20")
        val setup = Setup()
        val (network, app) = setup.network to setup.app
        network.hosts.clear()
        setup.start()
        val before = setup.mac.addresses

        // Never one that is not private.
        assertFalse(setup.mac.tryAddress(address("192.0.2.10")))
        assertFalse(setup.mac.tryAddress(address("127.0.0.1")))

        // Nobody there: it is out again after the round.
        assertTrue(setup.mac.tryAddress(new))
        network.settle()
        assertEquals(listOf(new to TriedAddress.NoAnswer), app.tried)
        val sockets = network.sockets.size
        setup.timePasses()
        assertTrue(network.sockets.drop(sockets).none { it.address == new })

        // A stranger. The round has ended by its answer, and that is no silence.
        network.hosts[new] = key("a stranger")
        app.tried.clear()
        assertTrue(setup.mac.tryAddress(new))
        network.settle()
        assertEquals(listOf(new to TriedAddress.AnotherKey), app.tried)
        assertTrue(network.sockets.all { it.sent.isEmpty() })
        assertEquals(before, setup.mac.addresses)
        assertEquals(emptyList(), app.books)

        // The Mac: every connection moves there.
        network.hosts[new] = network.macKey
        app.tried.clear()
        val last = network.sockets.size
        assertTrue(setup.mac.tryAddress(new))
        network.settle()
        assertEquals(listOf(new to TriedAddress.Kept), app.tried)
        assertEquals(listOf(new, setup.lan, new, setup.lan), network.sockets.drop(last).map { it.address })
        assertEquals(LinkState.Live, app.states.last())
        assertEquals(LinkState.Live, setup.screen.states.last())
        assertEquals(listOf(before.copy(typed = new)), app.books)

        // The Mac's own list doesn't push it out. With a connection there is nothing to try.
        assertEquals(new, app.books.last().learn(listOf(setup.vpn)).typed)
        assertFalse(setup.mac.tryAddress(setup.vpn))
    }

    @Test
    fun session_a_typed_address_is_given_up_without_a_network() {
        val new = address("192.168.7.20")
        val setup = Setup(automatic = false)
        setup.start()
        assertTrue(setup.mac.tryAddress(new))
        setup.mac.networkLost()
        assertEquals(listOf(new to TriedAddress.NotTried), setup.app.tried)
        assertFalse(setup.mac.tryAddress(new))
        setup.mac.networkChanged()
        assertTrue(setup.network.live.none { it.address == new })

        assertTrue(setup.mac.tryAddress(new))
        setup.mac.stop()
        assertEquals(2, setup.app.tried.size)
        assertFalse(setup.mac.tryAddress(new))
    }

    @Test
    fun session_a_typed_address_is_not_kept_if_the_mac_is_elsewhere() {
        val new = address("192.168.7.20")
        val setup = Setup(automatic = false)
        setup.start()
        assertTrue(setup.mac.tryAddress(new))
        setup.network.isAutomatic = true
        // The old address answers after all, and the typed one never does.
        setup.network.live.filter { it.address == setup.lan }.forEach { it.opens(setup.network.macKey) }
        setup.network.settle()
        assertEquals(LinkState.Live, setup.app.states.last())
        // Said once, or whoever waits for the end of the try would wait for good.
        assertEquals(listOf(new to TriedAddress.FoundElsewhere), setup.app.tried)
        assertNull(setup.mac.addresses.typed)
        setup.reconnect()
        assertEquals(1, setup.app.tried.size)
        assertTrue(setup.network.live.none { it.address == new })
    }

    @Test
    fun session_the_waits_double_until_the_mac_is_ready() {
        val setup = Setup(automatic = false)
        val client = setup.client()
        client.start()
        // It accepts the connection, and drops it. That is not a success.
        val waits = List(8) {
            val socket = setup.controlSockets().last()
            socket.opens(setup.network.macKey)
            socket.listener.onClosed()
            setup.network.settle()
            val wait = setup.scheduler.nextIn?.seconds
            setup.scheduler.timePasses()
            wait
        }
        assertEquals(listOf<Long?>(1, 2, 4, 8, 16, 32, 60, 60), waits)
        setup.network.isAutomatic = true
        setup.network.settle()
        assertEquals(LinkState.Live, setup.app.states.last())
        // It has held for a while.
        setup.scheduler.timePasses()
        setup.network.breakAll()
        setup.network.settle()
        assertEquals(1, setup.scheduler.nextIn?.seconds)
    }

    @Test
    fun session_a_mac_that_is_ready_and_then_drops_is_asked_less_and_less() {
        val setup = Setup(automatic = false)
        setup.network.isAutomatic = true
        setup.client().start()
        setup.network.settle()
        val waits = List(8) {
            assertEquals(LinkState.Live, setup.app.states.last())
            setup.network.breakAll()
            setup.network.settle()
            val wait = setup.scheduler.nextIn?.seconds
            setup.scheduler.timePasses()
            setup.network.settle()
            wait
        }
        assertEquals(listOf<Long?>(1, 2, 4, 8, 16, 32, 60, 60), waits)
    }

    @Test
    fun session_a_connection_that_brought_something_new_is_tried_again_soon() {
        val setup = Setup()
        setup.start()
        fun waitAfterDrop(): Long? {
            setup.socket.breaks()
            setup.network.settle()
            val wait = (setup.screen.states.last() as LinkState.Reconnecting).retryIn
            while (setup.screen.states.last() != LinkState.Live) setup.timePasses()
            return wait?.seconds
        }
        assertEquals(listOf<Long?>(1, 2, 4), List(3) { waitAfterDrop() })
        repeat(3) {
            setup.daemon.write("news $it")
            setup.network.settle()
            assertEquals(1, waitAfterDrop())
        }
    }

    @Test
    fun session_a_goodbye_from_the_mac_is_also_a_drop() {
        val setup = Setup()
        setup.start()
        val socket = setup.controlSockets().single()
        socket.isOver = true
        socket.listener.onClosed()
        setup.network.settle()
        val lost = LinkState.Reconnecting(LinkProblem.Lost, Duration.ofSeconds(1))
        assertEquals(lost, setup.app.states.last())
        setup.timePasses()
        assertEquals(LinkState.Live, setup.app.states.last())
        assertEquals(2, setup.controlSockets().size)
    }

    @Test
    fun session_a_round_ends_when_no_address_is_left() {
        val setup = Setup(automatic = false)
        setup.client(setup.lan, setup.vpn).start()
        val (lan, vpn) = setup.network.sockets
        lan.breaks(TransportProblem.Unreachable)
        setup.network.settle()
        assertEquals(LinkState.Connecting, setup.app.states.last())
        vpn.breaks(TransportProblem.Unreachable)
        setup.network.settle()
        val waiting = LinkState.Reconnecting(LinkProblem.Unreachable, Duration.ofSeconds(1))
        assertEquals(waiting, setup.app.states.last())
        setup.scheduler.timePasses()
        assertEquals(listOf(setup.lan, setup.vpn), setup.network.live.map { it.address })
    }

    @Test
    fun session_a_stranger_is_asked_less_and_less() {
        val setup = Setup(automatic = false)
        setup.client(setup.lan, setup.vpn).start()
        val waits = List(8) {
            val (lan, vpn) = setup.network.live
            lan.breaks(TransportProblem.WrongKey)
            vpn.breaks(TransportProblem.Unreachable)
            setup.network.settle()
            val wait = setup.scheduler.nextIn?.seconds
            setup.scheduler.timePasses()
            wait
        }
        assertEquals(listOf<Long?>(1, 2, 4, 8, 16, 32, 60, 60), waits)
    }

    @Test
    fun session_a_message_over_the_limit_is_asked_for_less_and_less() {
        val setup = Setup()
        setup.start()
        val waits = List(4) {
            setup.socket.breaks(TransportProblem.TooLarge)
            setup.network.settle()
            val state = setup.screen.states.last() as LinkState.Reconnecting
            assertEquals(LinkProblem.BadMessage, state.problem)
            setup.timePasses()
            assertEquals(LinkState.Live, setup.screen.states.last())
            state.retryIn?.seconds
        }
        assertEquals(listOf<Long?>(1, 2, 4, 8), waits)
    }

    @Test
    fun session_a_server_that_says_nothing_is_given_up() {
        val setup = Setup(automatic = false)
        setup.client().start()
        setup.controlSockets().single().opens(setup.network.macKey)
        setup.network.settle()
        assertEquals(30, setup.scheduler.nextIn?.seconds)
        setup.scheduler.timePasses()
        val waiting = LinkState.Reconnecting(LinkProblem.Unreachable, Duration.ofSeconds(1))
        assertEquals(waiting, setup.app.states.last())
        assertTrue(setup.controlSockets().single().isOver)
    }

    @Test
    fun session_a_new_network_connects_again_at_once() {
        val setup = Setup()
        setup.network.hosts.clear()
        setup.start()
        repeat(9) { setup.timePasses() }
        setup.network.hosts[setup.lan] = setup.network.macKey
        setup.mac.networkChanged()
        setup.network.settle()
        assertEquals(LinkState.Live, setup.app.states.last())
        assertEquals(LinkState.Live, setup.screen.states.last())
        assertTrue(setup.nothingWaits())

        // Also when connected, and what the old connection still says does not count.
        val old = setup.socket
        setup.mac.networkChanged()
        assertTrue(old.isOver)
        old.listener.onMessage("""{"type":"weather","seq":1}""")
        setup.network.settle()
        assertEquals(LinkState.Live, setup.screen.states.last())
        assertEquals(emptyList(), setup.screen.history)

        setup.mac.networkLost()
        assertEquals(LinkState.Offline(OfflineReason.NoNetwork), setup.app.states.last())
        assertEquals(emptyList(), setup.network.live)
        assertNull(setup.scheduler.nextIn)
        setup.mac.networkChanged()
        setup.network.settle()
        assertEquals(LinkState.Live, setup.screen.states.last())
    }

    @Test
    fun session_a_new_network_ends_the_wait_and_resets_it() {
        val setup = Setup(automatic = false)
        val client = setup.client()
        client.start()
        fun fails(): Long? {
            setup.network.live.single().breaks(TransportProblem.Unreachable)
            setup.network.settle()
            return setup.scheduler.nextIn?.seconds
        }
        repeat(5) {
            fails()
            setup.scheduler.timePasses()
        }
        assertEquals(32, fails())
        // This wait ends at the same moment, and may not start a second round.
        val overdue = setup.scheduler.nextTask
        client.networkChanged()
        overdue()
        assertEquals(7, setup.network.sockets.size)
        assertEquals(1, fails())
    }

    @Test
    fun session_what_a_replaced_connection_reports_changes_nothing() {
        val setup = Setup()
        setup.start()
        val old = setup.controlSockets().single()
        setup.network.isAutomatic = false
        setup.mac.networkChanged()
        assertTrue(old.isClosed, "no goodbye")
        val notOpen = setup.controlSockets().last()
        setup.mac.networkChanged()
        // A goodbye would wait for the handshake to finish.
        assertTrue(notOpen.isOver && !notOpen.isClosed)

        setup.network.isAutomatic = true
        setup.network.settle()
        val before = setup.app.states.toList()
        assertEquals(LinkState.Live, before.last())
        for (late in listOf(old, notOpen)) {
            late.listener.onOpen(setup.network.macKey)
            late.listener.onProblem(TransportProblem.KeyRefused(setup.network.macKey))
            late.listener.onProblem(TransportProblem.Broken)
            late.listener.onClosed()
        }
        setup.network.settle()
        assertEquals(before, setup.app.states)
        assertTrue(setup.nothingWaits())
    }

    @Test
    fun session_nothing_happens_after_a_stop() {
        val setup = Setup()
        setup.network.hosts.clear()
        setup.start()
        val overdue = setup.scheduler.nextTask
        setup.mac.stop()
        overdue()
        setup.mac.networkChanged()
        setup.network.settle()
        assertEquals(LinkState.Offline(OfflineReason.Off), setup.app.states.last())
        assertEquals(2, setup.network.sockets.size)
        assertNull(setup.scheduler.nextIn)
        assertNull(setup.mac.request(ControlOp.ListProjects))
    }

    @Test
    fun session_a_refusal_ends_the_tries_at_all_addresses() {
        val setup = Setup(automatic = false)
        setup.client(setup.lan, setup.vpn).start()
        setup.network.sockets.first().breaks(TransportProblem.KeyRefused(setup.network.macKey))
        setup.network.settle()
        assertEquals(LinkState.NotPaired, setup.app.states.last())
        assertEquals(emptyList(), setup.network.live)
        assertNull(setup.scheduler.nextIn)
    }

    @Test
    fun session_a_refused_key_means_not_paired_and_is_not_tried_again() {
        val setup = Setup(automatic = false)
        setup.start()
        val socket = setup.controlSockets().single()
        // With TLS 1.3 the refusal comes after the connection is open.
        socket.opens(setup.network.macKey)
        socket.breaks(TransportProblem.KeyRefused(setup.network.macKey))
        setup.network.settle()
        assertEquals(LinkState.NotPaired, setup.app.states.last())
        assertEquals(LinkState.NotPaired, setup.screen.states.last())
        assertNull(setup.scheduler.nextIn)
        setup.mac.networkChanged()
        assertEquals(emptyList(), setup.network.live)

        setup.network.isAutomatic = true
        setup.start()
        assertEquals(LinkState.Live, setup.screen.states.last())
    }

    @Test
    fun session_another_version_is_not_tried_again() {
        val errors = listOf(
            ControlLink.Error(ErrorCode.PROTO_MISMATCH, "update").encode(),
            ControlLink.Ready(PROTO + 1).encode(),
        )
        for (answer in errors) {
            val setup = Setup(automatic = false)
            setup.start()
            setup.controlSockets().single().opens(setup.network.macKey)
            setup.controlSockets().single().listener.onMessage(answer)
            setup.network.settle()
            assertEquals(LinkState.WrongVersion, setup.app.states.last())
            assertEquals(LinkState.WrongVersion, setup.screen.states.last())
            assertNull(setup.scheduler.nextIn)
        }
    }

    @Test
    fun session_control_requests_get_their_answer_or_none() {
        val setup = Setup()
        assertNull(setup.mac.request(ControlOp.ListProjects))
        setup.start()
        val ids = List(4) { assertNotNull(setup.mac.request(ControlOp.ListProjects)) }
        val projects = ControlResult.Projects(listOf("shop-api"))
        setup.controlSends(ControlReply(ids[1], projects).encode())
        setup.controlSends("""{"id":${ids[0]},"result":"weather"}""")
        setup.controlSends("""{"id":${ids[2]},"result":"projects"}""")
        // An event is not an answer, whatever it has in it.
        setup.controlSends("""{"id":${ids[3]},"event":"weather"}""")
        val replies = listOf<Pair<Long, ControlResult?>>(ids[1] to projects, ids[0] to null, ids[2] to null)
        assertEquals(replies, setup.app.replies)
        setup.network.breakAll()
        setup.network.settle()
        assertEquals(ids[3] to null, setup.app.replies.last())
        assertFalse(setup.app.states.last() == LinkState.Live)
    }

    @Test
    fun control_events_reach_the_app() {
        val setup = Setup()
        setup.start()
        val asked = ControlEvent.Attention(7, "s-0001", "login-fix", "question", 1, 41, handled = false)
        val events = listOf(
            asked,
            // As they come, also twice: the app knows what it has.
            asked,
            asked.copy(handled = true),
            ControlEvent.TestMessage("t-1", "Messages arrive here."),
            ControlEvent.TestNotification("t-2", "Notifications arrive here."),
            ControlEvent.DevicePaired(key("a tablet"), "My tablet", 5),
        )
        for (event in events) setup.controlSends(event.encode())
        assertEquals(events, setup.app.events)
        // The core needs these itself.
        setup.controlSends(ControlEvent.Addresses(listOf(setup.lan)).encode())
        assertEquals(events, setup.app.events)

        // Before `ready` nothing counts.
        val early = Setup(automatic = false)
        early.mac.start()
        early.network.settle()
        val socket = early.controlSockets().last()
        socket.opens(early.network.macKey)
        early.network.settle()
        socket.listener.onMessage(asked.encode())
        early.network.settle()
        assertEquals(emptyList(), early.app.events)
    }

    @Test
    fun `a try that is due later can come now, and nothing else is disturbed`() {
        val setup = Setup()
        setup.start()
        val connected = setup.network.sockets.toList()
        setup.mac.tryNow()
        setup.network.settle()
        assertEquals(connected, setup.network.sockets)
        assertEquals(LinkState.Live, setup.app.states.last())

        setup.network.hosts.clear()
        setup.network.breakAll()
        setup.network.settle()
        assertNotNull((setup.app.states.last() as LinkState.Reconnecting).retryIn)
        setup.network.isAutomatic = false
        val before = setup.network.sockets.size
        setup.mac.tryNow()
        val now = setup.network.live
        assertEquals(setOf("/control", "/session/s1"), now.map { it.path }.toSet())
        assertEquals(before + 2, setup.network.sockets.size)
        // A second time while those are being tried.
        setup.mac.tryNow()
        assertEquals(now, setup.network.live)

        setup.mac.stop()
        setup.mac.tryNow()
        assertEquals(emptyList(), setup.network.live)
    }

    @Test
    fun control_hello_names_the_last_event() {
        val setup = Setup()
        fun hellos() = setup.controlSockets().map { ControlHello.decode(it.sent.first()) }
        setup.start()
        assertEquals(listOf(ControlHello(PROTO, "phone")), hellos())

        // Each new connection asks the app anew.
        setup.app.stored = 0
        setup.reconnect()
        setup.app.stored = 1_700_000_000_041
        setup.reconnect()
        assertEquals(listOf(null, 0L, 1_700_000_000_041), hellos().map { it.lastEvent })
    }

    /** As this build sees a newer Mac. An older one sees `attention` the same way. */
    @Test
    fun control_an_unknown_event_is_skipped() {
        val setup = Setup()
        setup.start()
        val id = assertNotNull(setup.mac.request(ControlOp.ListProjects))
        val (states, sockets) = setup.app.states.toList() to setup.controlSockets().size
        setup.controlSends(
            """{"event":"weather","id":$id,"session":"s-0001","name":"login-fix","kind":"storm",""" +
                """"ts":1700000000041,"seq":41,"handled":false}""",
        )
        // Known, but of a kind that is not. The app decides what to say then.
        val storm = ControlEvent.Attention(id, "s-0001", "login-fix", "storm", 1, 41, handled = false)
        setup.controlSends(storm.encode())
        assertEquals(listOf<ControlEvent>(storm), setup.app.events)
        assertEquals(emptyList(), setup.app.replies)
        val projects = ControlResult.Projects(listOf("shop-api"))
        setup.controlSends(ControlReply(id, projects).encode())
        assertEquals(listOf<Pair<Long, ControlResult?>>(id to projects), setup.app.replies)
        assertEquals(states, setup.app.states)
        assertEquals(sockets, setup.controlSockets().size)
    }
}
