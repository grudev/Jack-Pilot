package dev.jackpilot.android.ui.components

import androidx.annotation.StringRes
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.res.stringResource
import dev.jackpilot.android.R
import dev.jackpilot.android.net.Cause
import dev.jackpilot.core.session.LinkState

/** Amber as long as the app goes on trying by itself, also while it waits for the next try. */
internal fun statusOf(state: LinkState): ConnectionStatus = when (state) {
    LinkState.Live -> ConnectionStatus.Connected
    LinkState.Connecting, is LinkState.Reconnecting -> ConnectionStatus.Reconnecting
    is LinkState.Offline, LinkState.NotPaired, LinkState.WrongVersion -> ConnectionStatus.Offline
}

@get:StringRes
internal val Cause.words: Int
    get() = when (this) {
        Cause.NoNetwork -> R.string.connection_no_network
        Cause.VpnNeeded -> R.string.connection_vpn_needed
        Cause.MachineOffline -> R.string.connection_machine_offline
        Cause.NoAnswer -> R.string.connection_no_answer
        Cause.AnotherComputer -> R.string.connection_another_computer
        Cause.BadMessage -> R.string.connection_bad_message
        Cause.UpdateNeeded -> R.string.connection_update_needed
        Cause.Removed -> R.string.connection_removed
        Cause.Off -> R.string.connection_off
    }

/** Why the buttons of a sheet are off. Null when they are not. */
@StringRes
internal fun whyOff(connection: LinkState, cause: Cause?): Int? =
    if (connection == LinkState.Live) null else cause?.words ?: R.string.connection_trying

/** How a banner offers to type another address. */
internal enum class AddressButton { Main, Quiet }

/** Null where another address can't help. */
internal val Cause.addressButton: AddressButton?
    get() = when (this) {
        Cause.MachineOffline -> AddressButton.Main
        // The VPN comes first. But the Mac can be in this very network, with a new address.
        Cause.VpnNeeded -> AddressButton.Quiet
        else -> null
    }

/** @param onAddress opens the sheet for another address, for the causes with an [addressButton] */
@Composable
internal fun ConnectionBanner(
    cause: Cause,
    modifier: Modifier = Modifier,
    onAddress: (() -> Unit)? = null,
) = OfflineBanner(
    stringResource(cause.words),
    modifier,
    action = stringResource(R.string.connection_type_address),
    onAction = onAddress?.takeIf { cause.addressButton != null },
    isQuiet = cause.addressButton == AddressButton.Quiet,
)
