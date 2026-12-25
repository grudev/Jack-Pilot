package dev.jackpilot.android.service

import android.content.Context
import android.net.InetAddresses
import androidx.core.content.edit
import dev.jackpilot.core.Fingerprint
import dev.jackpilot.core.PairingCode
import java.net.InetAddress
import java.time.Duration

/**
 * What the service needs to connect without a screen, for example after Android ended the process.
 * The secret of the pairing code is not part of it, so it never reaches the storage.
 */
class SavedConnection(
    val daemon: Fingerprint,
    val addresses: List<InetAddress>,
    val port: Int,
    val pingInterval: Duration,
) {
    constructor(code: PairingCode, pingInterval: Duration) :
        this(code.fingerprint, code.addresses, code.port, pingInterval)

    internal companion object {
        private const val DAEMON = "daemon"
        private const val ADDRESSES = "addresses"
        private const val PORT = "port"
        private const val PING_SECONDS = "ping_seconds"

        fun load(context: Context): SavedConnection? {
            val saved = preferences(context)
            val daemon = saved.getString(DAEMON, null)?.let(Fingerprint::parse) ?: return null
            val addresses = saved.getString(ADDRESSES, null) ?: return null
            return SavedConnection(
                daemon,
                addresses.split(',').map(InetAddresses::parseNumericAddress),
                saved.getInt(PORT, 0),
                Duration.ofSeconds(saved.getLong(PING_SECONDS, 0)),
            )
        }

        fun save(context: Context, connection: SavedConnection) = preferences(context).edit {
            putString(DAEMON, connection.daemon.toString())
            putString(ADDRESSES, connection.addresses.joinToString(",") { it.hostAddress!! })
            putInt(PORT, connection.port)
            putLong(PING_SECONDS, connection.pingInterval.seconds)
        }

        fun clear(context: Context) = preferences(context).edit { clear() }

        private fun preferences(context: Context) =
            context.getSharedPreferences("connection", Context.MODE_PRIVATE)
    }
}
