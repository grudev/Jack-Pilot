package dev.jackpilot.android.connect

import android.graphics.Color
import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.SystemBarStyle
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.activity.viewModels
import dev.jackpilot.android.service.Connection
import dev.jackpilot.android.ui.theme.JackPilotTheme

/**
 * Connects to a Mac with a pasted code, without pairing, and shows what the connection does:
 * `adb shell am start -n dev.jackpilot.android/.connect.ConnectActivity`
 */
class ConnectActivity : ComponentActivity() {
    private val model by viewModels<ConnectModel>()

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        enableEdgeToEdge(
            statusBarStyle = SystemBarStyle.dark(Color.TRANSPARENT),
            navigationBarStyle = SystemBarStyle.dark(Color.TRANSPARENT),
        )
        setContent {
            JackPilotTheme {
                ConnectScreen(model)
            }
        }
    }

    override fun onStart() {
        super.onStart()
        Connection.screenOpened(this)
    }

    override fun onStop() {
        super.onStop()
        Connection.screenClosed()
    }

    // Also after one of Android's own dialogs, which is where the answers change.
    override fun onResume() {
        super.onResume()
        model.onResume()
    }
}
