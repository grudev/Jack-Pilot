package dev.jackpilot.android.push

import android.app.Activity
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.Service
import android.content.BroadcastReceiver
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.ServiceConnection
import android.content.SharedPreferences
import android.content.pm.PackageManager
import android.content.pm.ServiceInfo
import android.os.Bundle
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.util.Base64
import android.util.Log
import androidx.core.content.edit
import dev.jackpilot.android.R
import java.io.IOException
import java.net.InetSocketAddress
import java.net.Socket
import java.net.URI
import java.security.SecureRandom
import kotlin.concurrent.thread
import org.json.JSONException
import org.json.JSONObject

/**
 * Stands in for the ntfy app on an emulator, which has none. It is in debug builds only, and off until
 * a test switches it on. It has a process of its own, so it goes on when Android ends the app's.
 *
 * On the Mac, a pretend ntfy listens on `127.0.0.1:8099`, and the daemon has `http://127.0.0.1:8099` as
 * its push server. Then:
 *
 *     adb -s emulator-5554 reverse tcp:8099 tcp:8099
 *     adb -s emulator-5554 shell am start -n dev.jackpilot.android/.push.PretendSwitch \
 *         --es server http://127.0.0.1:8099
 *
 * From then on the app finds an app that can receive for it, and "Switch on" in its screen "Push" gets
 * an address on that server: `<server>/up<12 letters or digits>?up=1`. The same command with another
 * server gives each registration a new address there, as when somebody changes ntfy's default server.
 * An address where nobody listens will do for that. To switch it off, which also ends what is
 * registered:
 *
 *     adb -s emulator-5554 shell am start -n dev.jackpilot.android/.push.PretendSwitch --ez off true
 *
 * What the pretend ntfy has to do, for the topic `<topic>` = `up…`:
 *
 * - `POST /<topic>?up=1`: the daemon's message. Keep its body, byte by byte, under a new id.
 * - `GET /<topic>/json?poll=1&since=<id or all>`, about once a second, in HTTP/1.0: status 200, no
 *   chunks, and one line for each message after that id, the oldest first, and then the end of the
 *   connection: `{"id":"…","event":"message","message":"<body in base64>","encoding":"base64"}`.
 *   Without `encoding`, `message` is taken as text. That is good for a push that nobody encrypted.
 *
 * To end only the app's own process, bring it to the background and use
 * `adb -s emulator-5554 shell am kill dev.jackpilot.android`. `am force-stop` ends this one too, and
 * Android then starts neither before somebody opens the app.
 *
 * It says nothing about the real ntfy app, about Doze, or about a battery manager.
 */
class PretendDistributor : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        val token = intent.getStringExtra("token") ?: return
        val store = PretendStore.of(context)
        when (intent.action) {
            "$DISTRIBUTOR.REGISTER" -> {
                // The same registration has the same address, as with ntfy.
                if (store.topicOf(token) == null) store.add(token)
                tellAddress(context, store, token)
            }
            "$DISTRIBUTOR.UNREGISTER" -> {
                store.remove(token)
                context.sendBroadcast(answer(context, "UNREGISTERED", token))
            }
        }
    }

    internal companion object {
        /** `release-clean.sh` looks for it: it may be in no release build. */
        const val MARK = "jackpilot-pretend-distributor"
        private const val DISTRIBUTOR = "org.unifiedpush.android.distributor"
        private const val CONNECTOR = "org.unifiedpush.android.connector"

        fun answer(context: Context, action: String, token: String): Intent =
            Intent("$CONNECTOR.$action").setPackage(context.packageName).putExtra("token", token)

        fun tellAddress(context: Context, store: PretendStore, token: String) {
            val endpoint = "${store.server}/${store.topicOf(token)}?up=1"
            val answer = answer(context, "NEW_ENDPOINT", token).putExtra("endpoint", endpoint)
            context.sendBroadcast(answer)
        }

        fun switch(context: Context, isOn: Boolean) = context.packageManager.setComponentEnabledSetting(
            ComponentName(context, PretendDistributor::class.java),
            if (isOn) {
                PackageManager.COMPONENT_ENABLED_STATE_ENABLED
            } else {
                PackageManager.COMPONENT_ENABLED_STATE_DEFAULT
            },
            PackageManager.DONT_KILL_APP,
        )
    }
}

/** What `adb` starts, and nobody else: the manifest asks for a permission that the shell has. */
class PretendSwitch : Activity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        val store = PretendStore.of(this)
        val server = intent.getStringExtra("server")?.trimEnd('/')
        val fetcher = Intent(this, PretendFetcher::class.java)
        if (server != null) {
            val isOther = store.server != null && store.server != server
            store.server = server
            PretendDistributor.switch(this, isOn = true)
            if (isOther) {
                for (token in store.tokens) {
                    store.add(token)
                    PretendDistributor.tellAddress(this, store, token)
                }
            }
            startForegroundService(fetcher)
        } else if (intent.getBooleanExtra("off", false)) {
            for (token in store.tokens) {
                sendBroadcast(PretendDistributor.answer(this, "UNREGISTERED", token))
            }
            store.clear()
            PretendDistributor.switch(this, isOn = false)
            stopService(fetcher)
        }
        finish()
    }
}

/** Which registrations there are. Only the process of the distributor uses it. */
internal class PretendStore(private val preferences: SharedPreferences) {
    var server: String?
        get() = preferences.getString(SERVER, null)
        set(value) = preferences.edit(commit = true) { putString(SERVER, value) }

    val tokens: List<String>
        get() = preferences.all.keys.filter { it.startsWith(TOPIC) }.map { it.removePrefix(TOPIC) }

    fun topicOf(token: String): String? = preferences.getString(TOPIC + token, null)

    /** With a new topic, also for one that is there. */
    fun add(token: String) {
        val letters = ('A'..'Z') + ('a'..'z') + ('0'..'9')
        val random = SecureRandom()
        val topic = "up" + String(CharArray(12) { letters[random.nextInt(letters.size)] })
        preferences.edit(commit = true) { putString(TOPIC + token, topic) }
    }

    fun remove(token: String) = preferences.edit(commit = true) { remove(TOPIC + token) }

    /** The id of the last message that was passed on. */
    fun last(topic: String): String = preferences.getString(LAST + topic, null) ?: "all"

    fun passed(topic: String, id: String) =
        preferences.edit(commit = true) { putString(LAST + topic, id) }

    fun clear() = preferences.edit(commit = true) { clear() }

    companion object {
        private const val SERVER = "server"
        private const val TOPIC = "topic "
        private const val LAST = "last "

        fun of(context: Context) = PretendStore(
            context.getSharedPreferences(PretendDistributor.MARK, Context.MODE_PRIVATE),
        )
    }
}

/** Fetches the messages, and passes each on once. */
class PretendFetcher : Service() {
    private val main = Handler(Looper.getMainLooper())

    @Volatile
    private var isOver = false
    private var worker: Thread? = null

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        val channel = NotificationChannel(
            PretendDistributor.MARK, "Pretend ntfy", NotificationManager.IMPORTANCE_LOW,
        )
        getSystemService(NotificationManager::class.java).createNotificationChannel(channel)
        val notification = Notification.Builder(this, channel.id)
            .setSmallIcon(R.drawable.ic_notification)
            .setContentTitle("Pretend ntfy")
            .build()
        startForeground(
            NOTIFICATION, notification, ServiceInfo.FOREGROUND_SERVICE_TYPE_CONNECTED_DEVICE,
        )
        if (worker == null) worker = thread { work(PretendStore.of(this)) }
        return START_STICKY
    }

    override fun onDestroy() {
        isOver = true
        super.onDestroy()
    }

    private fun work(store: PretendStore) {
        while (!isOver) {
            val server = store.server
            if (server != null) {
                for (token in store.tokens) store.topicOf(token)?.let { fetch(store, server, token, it) }
            }
            Thread.sleep(PAUSE_MS)
        }
    }

    private fun fetch(store: PretendStore, server: String, token: String, topic: String) {
        val lines = try {
            get(server, "/$topic/json?poll=1&since=${store.last(topic)}")
        } catch (e: IOException) {
            // The class only: what it says can have the address in it.
            Log.i(PretendDistributor.MARK, "nothing fetched: ${e.javaClass.simpleName}")
            return
        }
        for (line in lines) {
            val message = try {
                JSONObject(line)
            } catch (_: JSONException) {
                continue
            }
            if (message.optString("event") != "message") continue
            val body = message.optString("message")
            val bytes = if (message.optString("encoding") == "base64") {
                Base64.decode(body, Base64.DEFAULT)
            } else {
                body.encodeToByteArray()
            }
            store.passed(topic, message.getString("id"))
            passOn(token, message.getString("id"), bytes)
        }
    }

    /** The app is raised for a moment, as ntfy does it, so that it may start its own service. */
    private fun passOn(token: String, id: String, bytes: ByteArray) {
        val raise = Intent("org.unifiedpush.android.connector.RAISE_TO_FOREGROUND")
            .setPackage(packageName)
        val raised = object : ServiceConnection {
            override fun onServiceConnected(name: ComponentName, binder: IBinder) = Unit
            override fun onServiceDisconnected(name: ComponentName) = Unit
        }
        val isBound = bindService(raise, raised, BIND_AUTO_CREATE)
        sendBroadcast(
            PretendDistributor.answer(this, "MESSAGE", token)
                .putExtra("bytesMessage", bytes)
                .putExtra("id", id),
        )
        if (isBound) main.postDelayed({ unbindService(raised) }, RAISED_MS)
    }

    /** By hand, because the app allows no HTTP without TLS, and that also holds for this build. */
    private fun get(server: String, path: String): List<String> {
        val uri = URI(server)
        val port = if (uri.port == -1) 80 else uri.port
        return Socket().use { socket ->
            socket.connect(InetSocketAddress(uri.host, port), PATIENCE_MS)
            socket.soTimeout = PATIENCE_MS
            val request = "GET $path HTTP/1.0\r\nHost: ${uri.host}:$port\r\n\r\n"
            socket.getOutputStream().write(request.encodeToByteArray())
            val answer = socket.getInputStream().readBytes().decodeToString()
            val status = answer.substringBefore("\r\n").split(' ').getOrNull(1)
            if (status != "200") throw IOException("not found")
            answer.substringAfter("\r\n\r\n").lines().filter { it.isNotBlank() }
        }
    }

    private companion object {
        /** Neither the service's nor the push test's. */
        const val NOTIFICATION = 200
        const val PAUSE_MS = 1_000L
        const val PATIENCE_MS = 5_000
        const val RAISED_MS = 10_000L
    }
}
