package dev.jackpilot.android

import android.content.Intent
import android.graphics.Color
import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.SystemBarStyle
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.activity.viewModels
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.lifecycle.viewmodel.initializer
import androidx.lifecycle.viewmodel.viewModelFactory
import dev.jackpilot.android.home.AddressModel
import dev.jackpilot.android.home.AddressSheet
import dev.jackpilot.android.home.HomeModel
import dev.jackpilot.android.home.QuestionSheet
import dev.jackpilot.android.home.Questions
import dev.jackpilot.android.nav.Navigator
import dev.jackpilot.android.nav.Screens
import dev.jackpilot.android.notify.MessageCard
import dev.jackpilot.android.notify.Target
import dev.jackpilot.android.notify.targetOf
import dev.jackpilot.android.pairing.AndroidHost
import dev.jackpilot.android.pairing.PairingModel
import dev.jackpilot.android.pairing.PairingScreens
import dev.jackpilot.android.service.Connection
import dev.jackpilot.android.service.needsNewTry
import dev.jackpilot.android.ui.theme.JackPilotTheme

class MainActivity : ComponentActivity() {
    private val pairing by viewModels<PairingModel> {
        viewModelFactory { initializer { PairingModel(AndroidHost(application)) } }
    }
    private val home by viewModels<HomeModel> {
        viewModelFactory { initializer { HomeModel(Connection::request) } }
    }
    private val address by viewModels<AddressModel> {
        viewModelFactory { initializer { AddressModel(attempt = Connection::tryAddress) } }
    }
    private val questions by viewModels<Questions> {
        viewModelFactory { initializer { Questions.of(application) } }
    }

    /** What a tap on a notification wants to see. */
    private var tapped by mutableStateOf<Target?>(null)

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        // After a rotation the intent is still the old one.
        if (savedInstanceState == null) tapped = targetOf(intent)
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
                    LaunchedEffect(tapped) {
                        tapped?.let(navigator::go)
                        tapped = null
                    }
                    Screens(navigator, home, address, Connection.state, questions.refused)
                    AddressSheet(address, Connection.state)
                    QuestionSheet(questions, Connection.hasNewSession)
                } else {
                    // What was open belongs to a Mac that this phone may not have any more.
                    LaunchedEffect(Unit) {
                        navigator.reset()
                        tapped = null
                        home.forget()
                        address.done()
                    }
                    PairingScreens(pairing, state)
                }
                Connection.notifier?.let { MessageCard(it) }
            }
        }
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        tapped = targetOf(intent)
    }

    override fun onStart() {
        super.onStart()
        Connection.screenOpened(this)
    }

    override fun onResume() {
        super.onResume()
        // Also says it if the Mac has removed this phone.
        if (needsNewTry(Connection.state)) Connection.resume(this)
        pairing.refresh()
        // Android's settings may have changed.
        questions.look()
        Connection.screenResumed()
    }

    override fun onStop() {
        super.onStop()
        Connection.screenClosed()
    }
}
