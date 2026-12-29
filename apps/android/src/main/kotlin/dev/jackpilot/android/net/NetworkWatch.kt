package dev.jackpilot.android.net

import android.net.ConnectivityManager
import android.net.LinkProperties
import android.net.Network
import android.net.NetworkCapabilities
import android.net.NetworkRequest
import android.net.RouteInfo

/**
 * Tells which networks the phone has, a VPN too. It only looks: nothing here starts or changes one.
 *
 * @param onChange gets all of them, on the thread that the callback is registered with
 */
internal class NetworkWatch(
    private val onChange: (List<PhoneNetwork>) -> Unit,
) : ConnectivityManager.NetworkCallback() {
    private val networks = LinkedHashMap<Network, PhoneNetwork>()

    override fun onAvailable(network: Network) = change(network) { it }

    override fun onCapabilitiesChanged(network: Network, capabilities: NetworkCapabilities) {
        val isVpn = capabilities.hasTransport(NetworkCapabilities.TRANSPORT_VPN)
        change(network) { it.copy(isVpn = isVpn) }
    }

    override fun onLinkPropertiesChanged(network: Network, properties: LinkProperties) {
        // Others say where the network does not lead.
        val routes = properties.routes.filter { it.type == RouteInfo.RTN_UNICAST }
            .map { Route(it.destination.address, it.destination.prefixLength) }
        change(network) { it.copy(routes = routes) }
    }

    override fun onLost(network: Network) {
        networks.remove(network)
        onChange(networks.values.toList())
    }

    private fun change(network: Network, how: (PhoneNetwork) -> PhoneNetwork) {
        val old = networks[network]
        val new = how(old ?: PhoneNetwork(isVpn = false, routes = null))
        if (new == old) return
        networks[network] = new
        onChange(networks.values.toList())
    }

    companion object {
        /** A request leaves out VPNs unless it says otherwise. */
        val REQUEST: NetworkRequest = NetworkRequest.Builder()
            .removeCapability(NetworkCapabilities.NET_CAPABILITY_NOT_VPN)
            .build()
    }
}
