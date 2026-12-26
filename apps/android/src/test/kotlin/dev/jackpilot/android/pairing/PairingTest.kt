package dev.jackpilot.android.pairing

import com.google.zxing.BarcodeFormat
import com.google.zxing.qrcode.QRCodeWriter
import dev.jackpilot.android.R
import dev.jackpilot.android.net.DaemonClient
import dev.jackpilot.android.net.Door
import dev.jackpilot.android.net.FakeDaemon
import dev.jackpilot.android.net.JAVAS_REFUSAL
import dev.jackpilot.android.net.PhoneIdentity
import dev.jackpilot.android.net.keyFingerprint
import dev.jackpilot.android.net.loopback
import dev.jackpilot.android.net.toIdentity
import dev.jackpilot.android.service.Connection
import dev.jackpilot.android.service.FakePreferences
import dev.jackpilot.android.service.MacLink
import dev.jackpilot.android.service.SavedConnection
import dev.jackpilot.core.Fingerprint
import dev.jackpilot.core.PROTO
import dev.jackpilot.core.session.LinkState
import dev.jackpilot.core.session.Scheduler
import dev.jackpilot.core.session.Transport
import dev.jackpilot.core.wire.ControlLink
import dev.jackpilot.core.wire.PairReply
import dev.jackpilot.core.wire.PairRequest
import java.io.File
import java.lang.reflect.Modifier
import java.net.InetAddress
import java.nio.ByteBuffer
import java.security.cert.X509Certificate
import java.time.Duration
import java.util.Base64
import java.util.IdentityHashMap
import java.util.concurrent.Callable
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.Executors
import java.util.concurrent.LinkedBlockingQueue
import java.util.concurrent.TimeUnit
import javax.net.ssl.SSLContext
import javax.net.ssl.SSLServerSocket
import javax.net.ssl.SSLSocket
import javax.net.ssl.X509TrustManager
import javax.xml.parsers.DocumentBuilderFactory
import kotlin.concurrent.thread
import kotlin.test.AfterTest
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFails
import kotlin.test.assertFalse
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue
import mockwebserver3.MockResponse
import okhttp3.Response
import okhttp3.WebSocket
import okhttp3.WebSocketListener
import okhttp3.tls.HandshakeCertificates
import okhttp3.tls.HeldCertificate

/** From a picture or a text to a paired phone, against servers with the daemon's TLS rules. */
class PairingTest {
    private val mac = HeldCertificate.Builder().build()
    private val macKey = mac.certificate.keyFingerprint()
    private val phone = HeldCertificate.Builder().build().toIdentity()
    private val time = TestTime()
    private val host = TestHost()
    private val model = PairingModel(host)
    private val open = mutableListOf<AutoCloseable>()

    /** What the Mac has heard on the pairing port, and what it can answer on. */
    private val requests = LinkedBlockingQueue<Pair<String, WebSocket>>()
    private val controls = LinkedBlockingQueue<WebSocket>()

    private val pairing = pairingPort()
    private val pairDoor = Door(pairing).also { open += it }

    /** Only the phones on its list come in. */
    private val main = FakeDaemon(mac) { webSocket(Control()) }.also { open += it }

    @AfterTest
    fun stop() {
        time.run { model.back() }
        host.link?.stop()
        open.forEach { it.close() }
        time.end()
        Connection.state = Connection.Off
    }

    @Test
    fun pairing_reads_a_code_from_a_camera_picture() {
        val reader = QrReader()
        fun see(picture: Picture) {
            val text = picture.run { reader.read(brightness(), width, height, rowStride) }
            time.run { text?.let(model::scanned) }
        }
        // The same one each time: ZXing misses about one in a hundred codes in a picture that is
        // perfectly straight. In a hand it never stays that way. Nothing is connected to here.
        host.key = null
        val inCode = Fingerprint.ofKey(byteArrayOf(1))
        val read = PairingState.Check("My Mac", inCode)
        val upright = Picture.of(
            "jackpilot://pair?v=1&f=$inCode&s=${secret(1)}&a=127.0.0.1&p=47600&q=47601&n=TXkgTWFj",
        )
        for (picture in listOf(
            upright,
            upright.turned(),
            upright.turned().turned().turned(),
            upright.padded(64),
            upright.turned().padded(48),
        )) {
            time.run { model.openCamera() }
            see(picture)
            assertEquals(read, model.state, "not read: $picture")
            time.run { model.back() }
        }

        // Somebody else's code gets a calm sentence, and the camera goes on.
        time.run { model.openCamera() }
        see(Picture.of("https://example.com/menu").turned().padded(16))
        assertEquals(PairingState.Scan(isForeign = true), model.state)
        assertTrue(texts.getValue("scan_foreign").startsWith("This isn’t a Jack Pilot code."))
        see(Picture(1280, 720, ByteArray(1280 * 720) { 90 }))
        assertEquals(PairingState.Scan(isForeign = true), model.state)
        see(upright)
        assertEquals(read, model.state)

        // The camera can deliver one more picture after that.
        time.run { model.scanned("https://example.com/menu") }
        assertEquals(read, model.state)
    }

    @Test
    fun pairing_a_changed_fingerprint_sends_no_secret() {
        // It notes every byte that arrives inside TLS. With the right key that is the request for a
        // WebSocket, but no secret, because nobody has agreed yet.
        val control = Eavesdropper(mac)
        paste(code(1, pairPort = control.port))
        control.waitForText("GET /pair ")
        assertFalse(secret(1) in control.heard())
        time.run { model.back() }

        // Somebody answers with another key than the one in the code.
        val thief = HeldCertificate.Builder().build()
        val thiefKey = thief.certificate.keyFingerprint()
        val eavesdropper = Eavesdropper(thief)
        val stopped = PairingState.Check("My Mac", macKey, thiefKey, isReady = false)
        paste(code(2, pairPort = eavesdropper.port))
        waitFor(stopped)
        time.run { model.agree() }
        eavesdropper.waitForEnd()
        assertEquals("", eavesdropper.heard())
        assertEquals(stopped, model.state)
        time.run { model.back() }

        // Somebody takes the Mac's place while the user still looks at the keys.
        paste(code(3))
        waitFor(ready)
        val late = pairingPort(thief)
        pairDoor.leadTo(late)
        time.advance(Duration.ofSeconds(8))
        time.run { model.agree() }
        waitFor(stopped)
        time.run { model.agree() }
        assertEquals(stopped, model.state)
        assertEquals(0, late.server.requestCount)
        assertNull(requests.poll(300, TimeUnit.MILLISECONDS))
        assertNull(host.connected)
    }

    @Test
    fun pairing_says_expired_used_and_refused_apart() {
        val problems = mutableListOf<PairingProblem>()
        fun waitForProblem() {
            val start = waitFor("a problem") { it is PairingState.Start && it.problem != null }
            problems += checkNotNull((start as PairingState.Start).problem)
            assertNull(host.connected)
        }

        // Somebody at the Mac says no.
        paste(code(1))
        waitFor(ready)
        time.run { model.agree() }
        nextRequest().run {
            send(PairReply.Confirming.encode())
            waitFor(PairingState.Confirm(phone.fingerprint))
            send(PairReply.Refused("refused on the Mac").encode())
        }
        waitForProblem()
        assertEquals(PairingProblem.Refused, problems.last())

        // The same code again, while the Mac waits with a new one: it gets no secret any more.
        paste(code(1))
        waitFor(ready)
        time.run { model.agree() }
        waitForProblem()
        assertEquals(PairingProblem.Used, problems.last())
        assertTrue(requests.isEmpty())

        // The user takes too long.
        paste(code(2))
        waitFor(ready)
        time.advance(Duration.ofSeconds(299))
        assertEquals(ready, model.state)
        time.advance(Duration.ofSeconds(1))
        time.run { model.agree() }
        waitForProblem()
        assertEquals(PairingProblem.Expired, problems.last())
        assertTrue(requests.isEmpty())

        // The Mac refuses the code itself. Its words are the same for every reason, so they don't count.
        paste(code(3))
        waitFor(ready)
        time.run { model.agree() }
        nextRequest().send(PairReply.Refused("the code is wrong, used or too old").encode())
        waitForProblem()
        assertEquals(PairingProblem.NotAccepted, problems.last())

        // The Mac no longer waits for a phone, and only its main port answers.
        pairDoor.behind = {}
        paste(code(4))
        waitForProblem()
        assertEquals(PairingProblem.NotAccepted, problems.last())
        paste(code(1))
        waitForProblem()
        assertEquals(PairingProblem.Used, problems.last())
        paste(code(2))
        waitForProblem()
        assertEquals(PairingProblem.Expired, problems.last())

        // Nobody is there at all.
        paste(code(5, port = pairDoor.port))
        waitForProblem()
        assertEquals(PairingProblem.Unreachable, problems.last())

        val sentences = problems.toSet().map { it.sentence }
        assertEquals(5, sentences.toSet().size)
        assertTrue("expired" in PairingProblem.Expired.sentence)
        assertTrue("already" in PairingProblem.Used.sentence)
        assertTrue("refused" in PairingProblem.Refused.sentence)
        assertTrue("may have" in PairingProblem.NotAccepted.sentence)
    }

    @Test
    fun pairing_a_removed_phone_is_told() {
        pair(code(1))
        assertEquals(PairingState.Paired("My Mac"), model.state)
        time.run { model.back() }
        waitUntil { Connection.state == LinkState.Live }
        assertNull(model.stateWith(Connection.state))

        // As the daemon does it: off the list first, and then the connection ends.
        main.paired.clear()
        assertNotNull(controls.poll(10, TimeUnit.SECONDS)).close(1008, "not paired")
        waitUntil {
            time.advance(Duration.ofSeconds(1))
            Connection.state == LinkState.NotPaired
        }
        assertEquals(PairingState.Removed, model.stateWith(Connection.state))
        assertEquals("This phone was removed", texts["removed_title"])
        assertEquals("Pair again", texts["action_pair_again"])
        // Coming back to the app changes nothing.
        time.run { model.refresh() }
        assertEquals(PairingState.Removed, model.stateWith(Connection.state))

        time.run { model.pairAgain() }
        assertEquals(PairingState.Start(), model.stateWith(Connection.state))
        pair(code(2))
        waitUntil { Connection.state == LinkState.Live }
        assertEquals(PairingState.Paired("My Mac"), model.stateWith(Connection.state))
    }

    @Test
    fun pairing_the_secret_is_never_stored_or_shown() {
        val secret = secret(1)
        time.run { model.pasted = code(1) }
        assertTrue(holds(model, secret), "the search does not work")
        time.run { model.usePasted() }
        assertEquals("", model.pasted)
        val seen = mutableListOf<Any?>(model.state)
        waitFor(ready)
        seen += model.state
        // It is still needed, and only for this.
        assertTrue(holds(model, secret), "the search does not work")
        assertNull(requests.poll())

        time.run { model.agree() }
        val (text, socket) = assertNotNull(requests.poll(10, TimeUnit.SECONDS))
        assertEquals(PairRequest(PROTO, secret, "Test Phone 7"), PairRequest.decode(text))
        assertFalse(holds(model, secret), "still in memory after it was sent")
        assertFalse(holds(host, secret), "still in memory after it was sent")
        socket.send(PairReply.Confirming.encode())
        seen += waitFor(PairingState.Confirm(phone.fingerprint))
        main.paired += phone.fingerprint
        socket.send(PairReply.Paired("My Mac").encode())
        seen += waitFor(PairingState.Paired("My Mac"))
        waitUntil { Connection.state == LinkState.Live }
        assertTrue(requests.isEmpty(), "sent twice")

        assertEquals(macKey, assertNotNull(SavedConnection.load(host.preferences)).daemon)
        for (shown in seen + host.preferences.values.toList()) assertFalse(secret in "$shown")

        // Also when it was never sent.
        for (leave in listOf({ model.back() }, { model.openCamera() }, { model.cameraRefused() })) {
            time.run { model.pasted = code(1) }
            time.run(leave)
            assertFalse(holds(model, secret), "still in memory after leaving")
            time.run { model.back() }
        }
        paste(code(1).replace("&a=", "&b="))
        assertEquals(PairingState.Start(PairingProblem.Damaged), model.state)
        assertFalse(holds(model, secret), "still in memory after an error")
        paste(code(1))
        waitFor(ready)
        time.run { model.back() }
        assertFalse(holds(model, secret), "still in memory after cancelling")
    }

    @Test
    fun `a yes that got lost is found at the main port`() {
        paste(code(1))
        waitFor(ready)
        time.run { model.agree() }
        nextRequest().send(PairReply.Confirming.encode())
        waitFor(PairingState.Confirm(phone.fingerprint))
        pairing.breakAll()
        // Nobody has answered yet.
        waitUntil { main.knocks.get() == 1 }
        Thread.sleep(500)
        assertEquals(PairingState.Confirm(phone.fingerprint), model.state)

        main.paired += phone.fingerprint
        waitUntil {
            time.advance(Duration.ofSeconds(1))
            model.state == PairingState.Paired("My Mac")
        }
        assertEquals(macKey, host.connected?.daemon)
    }

    @Test
    fun `a yes in the background is a yes, and connects later`() {
        host.mayStart = false
        fun assertPaired() {
            assertEquals(PairingState.Paired("My Mac"), model.stateWith(Connection.state))
            assertEquals(macKey, assertNotNull(SavedConnection.load(host.preferences)).daemon)
            // With these two, the app connects when it comes to the front.
            assertEquals(Connection.Off, Connection.state)
            assertNull(host.link)
        }
        pair(code(1))
        assertPaired()
        time.run { model.pairAgain() }
        main.paired.clear()

        // The same for a yes that is found at the main port.
        paste(code(2))
        waitFor(ready)
        time.run { model.agree() }
        nextRequest().send(PairReply.Confirming.encode())
        waitFor(PairingState.Confirm(phone.fingerprint))
        main.paired += phone.fingerprint
        pairing.breakAll()
        waitFor(PairingState.Paired("My Mac"))
        assertPaired()
        time.run { model.pairAgain() }

        // Without the Mac in the storage it is not paired, whatever the reason.
        host.maySave = false
        pairDoor.behind = {}
        paste(code(3))
        waitFor(ready)
        assertFails { time.run { model.agree() } }
        assertFalse(model.state is PairingState.Paired)
    }

    @Test
    fun `without any answer it ends after a while`() {
        paste(code(1))
        waitFor(ready)
        time.run { model.agree() }
        nextRequest().send(PairReply.Confirming.encode())
        waitFor(PairingState.Confirm(phone.fingerprint))
        // The connection is still open, but the Mac has long given up.
        time.advance(Duration.ofSeconds(69))
        assertEquals(PairingState.Confirm(phone.fingerprint), model.state)
        time.advance(Duration.ofSeconds(1))
        waitFor(PairingState.Start(PairingProblem.NoAnswer))
        assertNull(host.connected)
    }

    @Test
    fun `a phone that the Mac knows already still needs a tap`() {
        main.paired += phone.fingerprint
        pairDoor.behind = {}
        paste(code(1))
        waitFor(ready)
        assertNull(host.connected)
        time.run { model.agree() }
        assertEquals(PairingState.Paired("My Mac"), model.state)
        assertEquals(macKey, host.connected?.daemon)
        assertTrue(requests.isEmpty())
    }

    @Test
    fun `after a long look at the keys the secret goes over a new connection`() {
        paste(code(1))
        waitFor(ready)
        // What the Mac says when it has waited too long. It is no answer to us.
        assertNotNull(greeted.poll(10, TimeUnit.SECONDS))
            .send(PairReply.Refused("the request took too long").encode())
        Thread.sleep(300)
        assertEquals(ready, model.state)
        assertEquals(1, pairing.server.requestCount)

        time.advance(Duration.ofSeconds(8))
        time.run { model.agree() }
        nextRequest()
        assertEquals(2, pairing.server.requestCount)
    }

    @Test
    fun `leaving is never a yes, and nothing comes after it`() {
        paste(code(1))
        waitFor(ready)
        time.run { model.agree() }
        val socket = nextRequest()
        socket.send(PairReply.Confirming.encode())
        waitFor(PairingState.Confirm(phone.fingerprint))
        time.run { model.back() }
        socket.send(PairReply.Paired("My Mac").encode())
        Thread.sleep(300)
        time.advance(Duration.ofSeconds(100))
        assertEquals(PairingState.Start(), model.state)
        assertNull(host.connected)
    }

    @Test
    fun `a code that can't be used says why`() {
        val good = code(1)
        val wrong = mapOf(
            "hello" to PairingProblem.NotACode,
            good.replace("v=1", "v=2") to PairingProblem.OtherVersion,
            good.dropLast(12) to PairingProblem.Damaged,
            good.replace("127.0.0.1", "192.0.2.10") to PairingProblem.NoPrivateAddress,
            code(1, pairPort = 0) to PairingProblem.Damaged,
            code(1, port = 0) to PairingProblem.Damaged,
        )
        for ((text, problem) in wrong) {
            paste(text)
            assertEquals(PairingState.Start(problem), model.state)
            assertEquals("", model.pasted)
        }
        // As a terminal copies a long line.
        paste(" " + good.chunked(40).joinToString("\n") + "\n")
        waitFor(ready)
    }

    @Test
    fun `without the camera or a key the first screen says so`() {
        time.run { model.cameraRefused() }
        assertEquals(PairingState.Start(PairingProblem.CameraRefused), model.state)
        time.run { model.openCamera() }
        time.run { model.cameraFailed() }
        assertEquals(PairingState.Start(PairingProblem.CameraFailed), model.state)
        host.key = Result.failure(IllegalStateException("broken"))
        paste(code(1))
        waitFor(PairingState.Start(PairingProblem.NoKey))
        assertEquals(0, pairing.knocks.get())
    }

    @Test
    fun `names have nothing in them that misleads`() {
        assertEquals("Phone 7", deviceName(" @\u202EPhone\n 7 "))
        assertEquals("Android", deviceName(null))
        assertEquals("Android", deviceName("@ \u200B"))
        val long = deviceName("a" + "\uD83D\uDCF1".repeat(100))
        assertEquals(64, long.codePointCount(0, long.length))
        assertEquals("My Mac", printable("My\u0000 \u2066Mac\u2028"))
    }

    private val ready = PairingState.Check("My Mac", macKey, macKey, isReady = true)

    private fun paste(text: String) = time.run {
        model.pasted = text
        model.usePasted()
    }

    /** All of it, with a yes from the Mac. */
    private fun pair(code: String) {
        paste(code)
        waitFor(ready)
        time.run { model.agree() }
        val socket = nextRequest()
        socket.send(PairReply.Confirming.encode())
        waitFor(PairingState.Confirm(phone.fingerprint))
        main.paired += phone.fingerprint
        socket.send(PairReply.Paired("My Mac").encode())
        waitFor(PairingState.Paired("My Mac"))
    }

    private fun nextRequest() = assertNotNull(requests.poll(10, TimeUnit.SECONDS)).second

    private fun secret(number: Int): String =
        Base64.getUrlEncoder().withoutPadding().encodeToString(ByteArray(16) { number.toByte() })

    /** Invented, for this Mac on the loopback interface. */
    private fun code(secret: Int, pairPort: Int = pairDoor.port, port: Int = main.port) =
        "jackpilot://pair?v=1&f=$macKey&s=${secret(secret)}&a=127.0.0.1&p=$port&q=$pairPort&n=TXkgTWFj"

    private fun waitFor(state: PairingState) = waitFor("$state") { it == state }

    private fun waitFor(what: String, isRight: (PairingState?) -> Boolean): PairingState? {
        repeat(1000) {
            model.state.let { if (isRight(it)) return it }
            Thread.sleep(10)
        }
        error("no $what, but ${model.state}")
    }

    private fun waitUntil(isSo: () -> Boolean) {
        repeat(200) { if (isSo()) return else Thread.sleep(50) }
        error("it never happened")
    }

    /** Connections to the pairing port, before anything is said on them. */
    private val greeted = LinkedBlockingQueue<WebSocket>()

    /** Any key comes in here. */
    private fun pairingPort(mac: HeldCertificate = this.mac) =
        FakeDaemon(mac, phone.fingerprint) { request ->
            assertEquals("/pair", request.url.encodedPath)
            webSocket(
                object : Quiet() {
                    override fun onOpen(webSocket: WebSocket, response: Response) {
                        greeted += webSocket
                    }

                    override fun onMessage(webSocket: WebSocket, text: String) {
                        requests += text to webSocket
                    }
                },
            )
        }.also { open += it }

    private fun webSocket(listener: WebSocketListener) =
        MockResponse.Builder().webSocketUpgrade(listener).build()

    private inner class Control : Quiet() {
        override fun onMessage(webSocket: WebSocket, text: String) {
            webSocket.send(ControlLink.Ready(PROTO).encode())
            controls += webSocket
        }
    }

    private open class Quiet : WebSocketListener() {
        override fun onClosing(webSocket: WebSocket, code: Int, reason: String) {
            webSocket.close(code, reason)
        }

        override fun onFailure(webSocket: WebSocket, t: Throwable, response: Response?) = Unit
    }

    /** A TLS server that never answers, and notes what it was sent. Any phone comes in. */
    private inner class Eavesdropper(key: HeldCertificate) : AutoCloseable {
        private val server: SSLServerSocket
        private val heard = StringBuffer()
        private val ended = LinkedBlockingQueue<Unit>()
        val port get() = server.localPort

        init {
            val keys = HandshakeCertificates.Builder().heldCertificate(key).build().keyManager
            val anybody = object : X509TrustManager {
                override fun checkClientTrusted(c: Array<out X509Certificate>, a: String) = Unit
                override fun checkServerTrusted(c: Array<out X509Certificate>, a: String) = Unit
                override fun getAcceptedIssuers(): Array<X509Certificate> = emptyArray()
            }
            val tls = SSLContext.getInstance("TLSv1.3")
            tls.init(arrayOf(keys), arrayOf(anybody), null)
            server = tls.serverSocketFactory.createServerSocket(0, 50, loopback) as SSLServerSocket
            server.needClientAuth = true
            open += this
            thread(isDaemon = true) {
                runCatching { while (true) listen(server.accept() as SSLSocket) }
            }
        }

        private fun listen(phone: SSLSocket) = thread(isDaemon = true) {
            // The phone hangs up in the middle, and that is what is tested.
            runCatching {
                phone.use {
                    val input = it.inputStream
                    while (true) heard.append(input.read().also { b -> check(b >= 0) }.toChar())
                }
            }
            ended += Unit
        }

        fun heard() = heard.toString()
        fun waitForText(text: String) = waitUntil { text in heard() }
        fun waitForEnd() = assertNotNull(ended.poll(10, TimeUnit.SECONDS), "nobody came")
        override fun close() = server.close()
    }

    private inner class TestHost : PairingHost {
        val preferences = FakePreferences()

        /** Null while it is still loading. */
        var key: Result<PhoneIdentity>? = Result.success(phone)
        var connected: SavedConnection? = null
        var link: MacLink? = null

        /** Android lets the service start only from the front. */
        var mayStart = true
        var maySave = true
        override val deviceName = "Test Phone 7"
        override val scheduler: Scheduler = time
        override val clock = { time.now }
        override val codes = KnownCodes(clock)
        override val isPaired get() = SavedConnection.load(preferences) != null
        override fun loadKey(then: (Result<PhoneIdentity>) -> Unit) {
            key?.let { time.post { then(it) } }
        }

        override fun client(key: PhoneIdentity, onError: (Throwable) -> Unit): Transport =
            DaemonClient(key, refusal = JAVAS_REFUSAL) { _, error -> onError(error) }

        // As Connection and its service do it.
        override fun connect(mac: SavedConnection) {
            connected = mac
            check(maySave) { "not saved" }
            SavedConnection.save(preferences, mac)
            // Android's own exception is one of these.
            check(mayStart) { "startForegroundService() not allowed" }
            val listener = object : MacLink.Listener {
                override fun onState(state: LinkState) {
                    Connection.state = state
                }

                override fun onWrongKey() = Unit
                override fun onTrying(isTrying: Boolean) = Unit
            }
            link = MacLink(
                mac, "test phone", client(phone) {}, allowLoopback = true,
                preferences, time, main = time::post, listener,
            ).apply { start(hasNetwork = true) }
        }

        override fun forget() {
            link?.stop()
            SavedConnection.forget(preferences, removed = false)
            Connection.state = Connection.Off
        }
    }

    /** One thread, whose clock stands still until [advance]. */
    private class TestTime : Scheduler {
        private val thread = Executors.newSingleThreadExecutor()
        private val timers = CopyOnWriteArrayList<Pair<Duration, () -> Unit>>()

        @Volatile
        var now: Duration = Duration.ofHours(1)
            private set

        override fun post(task: () -> Unit) {
            // A server that ends after the test may still have something to say.
            if (!thread.isShutdown) runCatching { thread.execute(task) }
        }

        override fun after(delay: Duration, task: () -> Unit): Scheduler.Timer {
            val timer = now + delay to task
            timers += timer
            return Scheduler.Timer { timers.removeIf { it === timer } }
        }

        fun run(task: () -> Unit): Unit = thread.submit(Callable { task() }).get(10, TimeUnit.SECONDS)

        fun advance(by: Duration) = run {
            now += by
            for (timer in timers.filter { it.first <= now }.sortedBy { it.first }) {
                if (timers.remove(timer)) timer.second()
            }
        }

        fun end() {
            thread.shutdownNow()
        }
    }

    /** One brightness for each pixel, as in the first plane of what a camera delivers. */
    private class Picture(
        val width: Int,
        val height: Int,
        private val pixels: ByteArray,
        val rowStride: Int = width,
    ) {
        private operator fun get(x: Int, y: Int) = pixels[y * rowStride + x]

        /** The last row ends without the padding, as Android delivers it. */
        fun brightness(): ByteBuffer {
            val size = rowStride * (height - 1) + width
            return ByteBuffer.allocateDirect(size).put(pixels, 0, size).flip() as ByteBuffer
        }

        fun turned() = Picture(height, width, ByteArray(pixels.size)).also {
            for (y in 0 until height) for (x in 0 until width) {
                it.pixels[x * height + (height - 1 - y)] = this[x, y]
            }
        }

        /** With something else in the padding than the picture. */
        fun padded(by: Int): Picture {
            val stride = width + by
            val wide = ByteArray(stride * height) { (it * 31).toByte() }
            for (y in 0 until height) for (x in 0 until width) wide[y * stride + x] = this[x, y]
            return Picture(width, height, wide, stride)
        }

        override fun toString() = "$width x $height, a row takes $rowStride"

        companion object {
            /** A code on a screen that is not quite white, off the middle. */
            fun of(text: String): Picture {
                val code = QRCodeWriter().encode(text, BarcodeFormat.QR_CODE, 500, 500)
                val pixels = ByteArray(1280 * 720) { i ->
                    val (x, y) = i % 1280 - 600 to i / 1280 - 90
                    val isDark = x in 0 until 500 && y in 0 until 500 && code[x, y]
                    (if (isDark) 45 else 190).toByte()
                }
                return Picture(1280, 720, pixels)
            }
        }
    }

    /**
     * Whether the text, or the bytes it stands for, can be reached from [start] through objects of this
     * app and what they hold.
     */
    private fun holds(start: Any, secret: String): Boolean {
        val bytes = Base64.getUrlDecoder().decode(secret)
        val seen = IdentityHashMap<Any, Unit>()
        val left = ArrayDeque(listOf(start))
        while (left.isNotEmpty()) {
            val next = left.removeLast()
            if (seen.put(next, Unit) != null) continue
            when (next) {
                is CharSequence -> if (secret in next) return true
                is ByteArray -> if (next.contentEquals(bytes)) return true
                is InetAddress, is Class<*> -> Unit
                is Map<*, *> -> left.addAll((next.keys + next.values).filterNotNull())
                is Iterable<*> -> left.addAll(next.filterNotNull())
                is Array<*> -> left.addAll(next.filterNotNull())
                else -> {
                    // Java's own classes are closed to this, and none of ours hides a secret there.
                    val isOurs = next.javaClass.name.run {
                        startsWith("dev.jackpilot") || startsWith("androidx.compose.runtime")
                    }
                    if (!isOurs || next === this) continue
                    for (type in generateSequence<Class<*>>(next.javaClass) { it.superclass }) {
                        for (field in type.declaredFields) {
                            if (Modifier.isStatic(field.modifiers) || field.type.isPrimitive) continue
                            if (runCatching { field.isAccessible = true }.isFailure) continue
                            field[next]?.let(left::add)
                        }
                    }
                }
            }
        }
        return false
    }

    private val PairingProblem.sentence: String
        get() {
            val name = R.string::class.java.fields.single { it.getInt(null) == text }.name
            return texts.getValue(name)
        }

    private companion object {
        /** What the screens say. The tests run in the folder of the module. */
        val texts: Map<String, String> by lazy {
            val file = File("src/main/res/values/strings.xml")
            val all = DocumentBuilderFactory.newInstance().newDocumentBuilder().parse(file)
                .getElementsByTagName("string")
            (0 until all.length).associate { i ->
                val text = all.item(i)
                text.attributes.getNamedItem("name").nodeValue to text.textContent
            }
        }
    }
}
