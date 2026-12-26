package dev.jackpilot.android

import android.graphics.Color
import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.SystemBarStyle
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.activity.viewModels
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.lifecycle.viewmodel.initializer
import androidx.lifecycle.viewmodel.viewModelFactory
import dev.jackpilot.android.home.HomeModel
import dev.jackpilot.android.nav.Navigator
import dev.jackpilot.android.nav.Screens
import dev.jackpilot.android.pairing.AndroidHost
import dev.jackpilot.android.pairing.PairingModel
import dev.jackpilot.android.pairing.PairingScreens
import dev.jackpilot.android.service.Connection
import dev.jackpilot.android.ui.theme.JackPilotTheme

class MainActivity : ComponentActivity() {
    private val pairing by viewModels<PairingModel> {
        viewModelFactory { initializer { PairingModel(AndroidHost(application)) } }
    }
    private val home by viewModels<HomeModel> {
        viewModelFactory { initializer { HomeModel(Connection::request) } }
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
                val navigator = rememberSaveable(saver = Navigator.Saver) { Navigator() }
                val state = pairing.stateWith(Connection.state)
                if (state == null) {
                    Screens(navigator, home, Connection.state)
                } else {
                    // What was open belongs to a Mac that this phone may not have any more.
                    LaunchedEffect(Unit) {
                        navigator.reset()
                        home.forget()
                    }
                    PairingScreens(pairing, state)
                }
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
