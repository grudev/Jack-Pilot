package dev.jackpilot.android.ui.components

import androidx.compose.foundation.layout.size
import androidx.compose.material3.Icon
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.StrokeJoin
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.graphics.vector.PathBuilder
import androidx.compose.ui.graphics.vector.path
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.unit.TextUnit
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp

object JackIcons {
    val Check = icon("Check") {
        moveTo(5f, 12.5f)
        lineTo(10f, 17.5f)
        lineTo(19f, 7f)
    }
    val Cross = icon("Cross") {
        moveTo(6.5f, 6.5f)
        lineTo(17.5f, 17.5f)
        moveTo(17.5f, 6.5f)
        lineTo(6.5f, 17.5f)
    }

    /** A ring with a stroke through it. */
    val Offline = icon("Offline") {
        ring()
        moveTo(6f, 6f)
        lineTo(18f, 18f)
    }
    val Connecting = icon("Connecting", stroke = 4.5f) {
        for (x in listOf(4f, 12f, 20f)) {
            moveTo(x, 12f)
            lineTo(x + 0.01f, 12f)
        }
    }
    val More = icon("More", stroke = 4.5f) {
        for (y in listOf(5f, 12f, 19f)) {
            moveTo(12f, y)
            lineTo(12.01f, y)
        }
    }
    val Back = icon("Back", mirrored = true) {
        moveTo(19f, 12f)
        lineTo(5f, 12f)
        moveTo(11f, 6f)
        lineTo(5f, 12f)
        lineTo(11f, 18f)
    }
    val Send = icon("Send") {
        moveTo(12f, 19f)
        lineTo(12f, 5f)
        moveTo(6f, 11f)
        lineTo(12f, 5f)
        lineTo(18f, 11f)
    }

    private fun PathBuilder.ring() {
        moveTo(3.5f, 12f)
        arcTo(8.5f, 8.5f, 0f, isMoreThanHalf = true, isPositiveArc = true, 20.5f, 12f)
        arcTo(8.5f, 8.5f, 0f, isMoreThanHalf = true, isPositiveArc = true, 3.5f, 12f)
    }

    private fun icon(
        name: String,
        mirrored: Boolean = false,
        stroke: Float = 2.6f,
        draw: PathBuilder.() -> Unit,
    ) = ImageVector.Builder(name, 24.dp, 24.dp, 24f, 24f, autoMirror = mirrored).path(
        stroke = SolidColor(Color.White),
        strokeLineWidth = stroke,
        strokeLineCap = StrokeCap.Round,
        strokeLineJoin = StrokeJoin.Round,
        pathBuilder = draw,
    ).build()
}

/** An icon that grows with the text beside it. A null [description] means the text says it all. */
@Composable
internal fun InlineIcon(
    icon: ImageVector,
    description: String?,
    tint: Color,
    modifier: Modifier = Modifier,
    size: TextUnit = 18.sp,
) {
    val side = with(LocalDensity.current) { size.toDp() }
    Icon(icon, contentDescription = description, modifier = modifier.size(side), tint = tint)
}
