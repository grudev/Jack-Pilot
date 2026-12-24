package dev.jackpilot.android

import android.content.Context
import android.content.Intent
import androidx.compose.ui.semantics.SemanticsActions
import androidx.compose.ui.semantics.SemanticsNode
import androidx.compose.ui.semantics.SemanticsProperties
import androidx.compose.ui.semantics.getOrNull
import androidx.compose.ui.test.SemanticsMatcher
import androidx.compose.ui.test.hasClickAction
import androidx.compose.ui.test.hasSetTextAction
import androidx.compose.ui.test.junit4.v2.createEmptyComposeRule
import androidx.compose.ui.text.TextLayoutResult
import androidx.compose.ui.unit.dp
import androidx.test.core.app.ActivityScenario
import androidx.test.core.app.ApplicationProvider
import dev.jackpilot.android.gallery.GalleryActivity
import dev.jackpilot.android.gallery.GalleryPage
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test

/** Runs at the font size the device is set to, so run it once at 100% and once at 200%. */
class GalleryLayoutTest {
    @get:Rule
    val compose = createEmptyComposeRule()

    @Test
    fun touchTargetsAreLargeEnough() = onEveryPage { name ->
        val minimum = with(compose.density) { 48.dp.toPx() } - 0.5f
        val nodes = compose.onAllNodes(hasClickAction() or hasSetTextAction()).fetchSemanticsNodes()
        for (node in nodes) {
            val size = node.size
            assertTrue(
                "$name: ${node.describe()} is $size px, needs $minimum",
                size.width >= minimum && size.height >= minimum,
            )
        }
        nodes.size
    }

    @Test
    fun noTextIsCutOff() = onEveryPage { name ->
        val hasLayout = SemanticsMatcher.keyIsDefined(SemanticsActions.GetTextLayoutResult)
        val nodes = compose.onAllNodes(hasLayout, useUnmergedTree = true).fetchSemanticsNodes()
        for (node in nodes) {
            val results = mutableListOf<TextLayoutResult>()
            compose.runOnUiThread {
                node.config[SemanticsActions.GetTextLayoutResult].action?.invoke(results)
            }
            val layout = results.single()
            assertNull("$name: ${node.describe()}", layout.cutOff())
            val left = node.positionInRoot.x
            val width = node.topmost.size.width
            assertTrue(
                "$name: ${node.describe()} leaves the screen",
                left >= 0 && left + node.size.width <= width,
            )
        }
        nodes.size
    }

    private fun onEveryPage(check: (String) -> Int) {
        val context = ApplicationProvider.getApplicationContext<Context>()
        for (language in listOf("en", "bg")) {
            for (page in GalleryPage.entries) {
                val intent = Intent(context, GalleryActivity::class.java)
                    .putExtra(GalleryActivity.EXTRA_PAGE, page.ordinal)
                    .putExtra(GalleryActivity.EXTRA_LANGUAGE, language)
                ActivityScenario.launch<GalleryActivity>(intent).use {
                    compose.waitForIdle()
                    val checked = check("$page in $language")
                    assertTrue("nothing to check on $page", checked > 0 || page == GalleryPage.Type)
                }
            }
        }
    }

    /** `hasVisualOverflow` won't do: it compares with the space on offer, not with the text. */
    private fun TextLayoutResult.cutOff(): String? {
        if (didOverflowHeight) return "too tall for $size"
        if (getLineEnd(lineCount - 1) < layoutInput.text.length) return "ends early"
        for (line in 0 until lineCount) {
            val start = getLineStart(line)
            val end = getLineEnd(line, visibleEnd = true)
            if (end <= start) continue
            val width = getBoundingBox(end - 1).right - getBoundingBox(start).left
            // Character boxes are rounded, which adds up to a pixel or two on a long line.
            if (isLineEllipsized(line) || width > size.width + layoutInput.density.density) {
                return "line $line is $width px wide in $size"
            }
        }
        return null
    }

    private val SemanticsNode.topmost: SemanticsNode
        get() = generateSequence(this) { it.parent }.last()

    private fun SemanticsNode.describe(): String =
        (config.getOrNull(SemanticsProperties.Text)?.joinToString()
            ?: config.getOrNull(SemanticsProperties.ContentDescription)?.joinToString()
            ?: "node $id").take(40)
}
