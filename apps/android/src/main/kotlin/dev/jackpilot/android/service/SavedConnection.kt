package dev.jackpilot.android.service

import android.content.Context
import android.content.SharedPreferences
import androidx.core.content.edit
import dev.jackpilot.android.BuildConfig
import dev.jackpilot.android.net.DaemonClient
import dev.jackpilot.core.Fingerprint
import dev.jackpilot.core.PairingCode
import dev.jackpilot.core.session.AddressBook
import java.time.Duration

/**
 * What the service needs to connect without a screen, for example after Android ended the process.
 * The secret of the pairing code is not part of it, so it never reaches the storage.
 */
data class SavedConnection(
    val daemon: Fingerprint,
    val addresses: AddressBook,
    val port: Int,
    val pingInterval: Duration = DaemonClient.DEFAULT_PING_INTERVAL,
    /** This phone's name at the Mac, once the Mac has said it. */
    val myName: String? = null,
) {
    companion object {
        private const val DAEMON = "daemon"
        private const val ADDRESSES = "addresses"
        private const val PORT = "port"

        /** Not the usual one, or a phone that is paired already would never get a better one. */
        private const val TEST_PING_SECONDS = "test_ping_seconds"
        private const val MY_NAME = "my_name"
        private const val REMOVED = "removed"

        /** Null if there is nothing in the code that this app may connect to. */
        fun of(code: PairingCode, allowLoopback: Boolean = BuildConfig.DEBUG): SavedConnection? {
            val addresses = AddressBook.of(code, allowLoopback) ?: return null
            // The parser takes 0, as the Mac's does, but nothing can listen there.
            return if (code.port == 0) null else SavedConnection(code.fingerprint, addresses, code.port)
        }

        /** Null means not paired. So does anything that can't be read. */
        internal fun load(
            preferences: SharedPreferences,
            allowLoopback: Boolean = BuildConfig.DEBUG,
        ): SavedConnection? {
            // Reading one by one throws if a value has another type.
            val saved = preferences.all
            val daemon = (saved[DAEMON] as? String)?.let(Fingerprint::parse)
            val addresses = (saved[ADDRESSES] as? String)
                ?.let { AddressBook.decode(it, allowLoopback) }
            val port = (saved[PORT] as? Int)?.takeIf { it in 1..0xffff }
            // Zero would turn the pings off.
            val ping = (saved[TEST_PING_SECONDS] as? Long)?.takeIf { it in 1..3600 }
                ?.let(Duration::ofSeconds)
                ?: DaemonClient.DEFAULT_PING_INTERVAL
            if (daemon == null || addresses == null || port == null) return null
            val name = saved[MY_NAME] as? String
            return SavedConnection(daemon, addresses, port, ping, name)
        }

        internal fun save(preferences: SharedPreferences, connection: SavedConnection) =
            preferences.edit {
                clear()
                putString(DAEMON, connection.daemon.toString())
                putString(ADDRESSES, connection.addresses.encode())
                putInt(PORT, connection.port)
                connection.pingInterval.takeIf { it != DaemonClient.DEFAULT_PING_INTERVAL }
                    ?.let { putLong(TEST_PING_SECONDS, it.seconds) }
                connection.myName?.let { putString(MY_NAME, it) }
            }

        /** @param removed whether it was the Mac that ended the pairing */
        internal fun forget(preferences: SharedPreferences, removed: Boolean) = preferences.edit {
            clear()
            if (removed) putBoolean(REMOVED, true)
        }

        /** True until the next pairing, so that a screen can say it after a restart too. */
        internal fun wasRemoved(preferences: SharedPreferences): Boolean =
            preferences.all[REMOVED] == true

        internal fun preferences(context: Context): SharedPreferences =
            context.getSharedPreferences("connection", Context.MODE_PRIVATE)
    }
}
