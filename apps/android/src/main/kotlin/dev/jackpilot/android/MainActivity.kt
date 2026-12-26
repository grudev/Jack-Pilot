package dev.jackpilot.android

import android.graphics.Color
import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.SystemBarStyle
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.activity.viewModels
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.material3.Surface
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.tooling.preview.Preview
import androidx.lifecycle.viewmodel.initializer
import androidx.lifecycle.viewmodel.viewModelFactory
import dev.jackpilot.android.pairing.AndroidHost
import dev.jackpilot.android.pairing.PairingModel
import dev.jackpilot.android.pairing.PairingScreens
import dev.jackpilot.android.service.Connection
import dev.jackpilot.android.service.isTrying
import dev.jackpilot.android.ui.components.ConnectionStatus
import dev.jackpilot.android.ui.components.JackTopBar
import dev.jackpilot.android.ui.theme.JackPilotTheme
import dev.jackpilot.core.session.LinkState

class MainActivity : ComponentActivity() {
    private val pairing by viewModels<PairingModel> {
        viewModelFactory { initializer { PairingModel(AndroidHost(application)) } }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        // The app is always dark, so the bar icons stay light even when the system is not.
        enableEdgeToEdge(
            statusBarStyle = SystemBarStyle.dark(Color.TRANSPARENT),
            navigationBarStyle = SystemBarStyle.dark(Color.TRANSPARENT),
        )
        setContent {
            JackPilotTheme {
                val state = pairing.stateWith(Connection.state)
                if (state != null) PairingScreens(pairing, state) else HomeScreen(Connection.state)
            }
        }
    }

    override fun onResume() {
        super.onResume()
        // After a reboot, for example, nothing else starts the service again.
        if (Connection.state == Connection.Off) Connection.resume(this)
        pairing.refresh()
    }
}

@Composable
fun HomeScreen(connection: LinkState) {
    Surface(modifier = Modifier.fillMaxSize()) {
        Column {
            JackTopBar(stringResource(R.string.app_name), statusOf(connection))
        }
    }
}

private fun statusOf(state: LinkState): ConnectionStatus = when {
    state == LinkState.Live -> ConnectionStatus.Connected
    state.isTrying -> ConnectionStatus.Connecting
    else -> ConnectionStatus.Offline
}

@Preview
@Composable
private fun HomeScreenPreview() {
    JackPilotTheme {
        HomeScreen(LinkState.Live)
    }
}
