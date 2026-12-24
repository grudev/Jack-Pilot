package dev.jackpilot.android.ui.theme

import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.Shapes
import androidx.compose.ui.unit.dp

object JackShapes {
    val YourBubble = RoundedCornerShape(20.dp, 20.dp, bottomEnd = 5.dp, bottomStart = 20.dp)
    val JackBubble = RoundedCornerShape(20.dp, 20.dp, bottomEnd = 20.dp, bottomStart = 5.dp)
    val Row = RoundedCornerShape(16.dp)
    val Code = RoundedCornerShape(14.dp)
    val Sheet = RoundedCornerShape(topStart = 28.dp, topEnd = 28.dp)

    /** Fully round up to 80 dp high. A fixed radius keeps tall, wrapped labels out of the corners. */
    val Button = RoundedCornerShape(40.dp)
    val Input = RoundedCornerShape(32.dp)
}

internal val MaterialShapes = Shapes(
    small = JackShapes.Row,
    medium = JackShapes.Row,
    large = JackShapes.Row,
)

object JackSizes {
    val TouchTarget = 48.dp
}
