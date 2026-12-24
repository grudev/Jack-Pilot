package dev.jackpilot.android.gallery

import android.app.LocaleManager
import android.graphics.Color
import android.os.Bundle
import android.os.LocaleList
import androidx.activity.ComponentActivity
import androidx.activity.SystemBarStyle
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import dev.jackpilot.android.ui.theme.JackPilotTheme

/**
 * Shows every component in every state, for screenshots:
 * `adb shell am start -n dev.jackpilot.android/.gallery.GalleryActivity --ei page 0 --es lang bg`
 */
class GalleryActivity : ComponentActivity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        val bulgarian = intent.getStringExtra(EXTRA_LANGUAGE) == "bg"
        // Dialogs read the language from the activity, so it has to be set for the whole app.
        // Android recreates the activity when this changes something.
        getSystemService(LocaleManager::class.java).applicationLocales =
            LocaleList.forLanguageTags(if (bulgarian) "bg" else "en")
        enableEdgeToEdge(
            statusBarStyle = SystemBarStyle.dark(Color.TRANSPARENT),
            navigationBarStyle = SystemBarStyle.dark(Color.TRANSPARENT),
        )
        val pages = GalleryPage.entries
        val page = pages[intent.getIntExtra(EXTRA_PAGE, 0).coerceIn(pages.indices)]
        setContent {
            JackPilotTheme {
                Gallery(page, if (bulgarian) BulgarianSamples else EnglishSamples)
            }
        }
    }

    companion object {
        const val EXTRA_PAGE = "page"
        const val EXTRA_LANGUAGE = "lang"
    }
}
