package dev.jackpilot.android.ui.theme

import androidx.compose.material3.Typography
import androidx.compose.ui.text.ExperimentalTextApi
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.Font
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontVariation
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.sp
import dev.jackpilot.android.R

// Neither font has Cyrillic. Android then draws the missing letters with the system font,
// letter by letter, so mixed text needs no handling here.

@OptIn(ExperimentalTextApi::class)
private val Anybody = FontFamily(
    Font(
        R.font.anybody,
        weight = FontWeight.Bold,
        variationSettings = FontVariation.Settings(
            FontVariation.weight(700),
            FontVariation.width(104f),
        ),
    ),
)

@OptIn(ExperimentalTextApi::class)
private fun instrumentSans(weight: Int) = Font(
    R.font.instrument_sans,
    weight = FontWeight(weight),
    variationSettings = FontVariation.Settings(FontVariation.weight(weight)),
)

private val InstrumentSans = FontFamily(
    instrumentSans(400),
    instrumentSans(550),
    instrumentSans(650),
)

object JackType {
    /** For titles written by us. Names and generated text use [BodyStrong]. */
    val Title = TextStyle(
        fontFamily = Anybody,
        fontWeight = FontWeight.Bold,
        fontSize = 25.sp,
        lineHeight = 28.sp,
    )
    val SheetTitle = Title.copy(fontSize = 22.sp, lineHeight = 26.sp)

    val Body = TextStyle(
        fontFamily = InstrumentSans,
        fontWeight = FontWeight.Normal,
        fontSize = 17.sp,
        lineHeight = 24.sp,
    )
    val BodyMedium = Body.copy(fontWeight = FontWeight(550))
    val BodyStrong = Body.copy(fontWeight = FontWeight(650))

    /** The smallest text in the app. */
    val Small = Body.copy(fontSize = 15.sp, lineHeight = 21.sp)

    val Code = TextStyle(
        fontFamily = FontFamily.Monospace,
        fontWeight = FontWeight.Medium,
        fontSize = 15.sp,
        lineHeight = 23.sp,
    )
    val Key = Code.copy(fontWeight = FontWeight.SemiBold, fontSize = 17.sp, lineHeight = 26.sp)
    val LargeKey = Key.copy(fontSize = 28.sp, lineHeight = 38.sp)
}

/** Every slot is set: Material's own defaults go down to 11 sp and use another font. */
internal val MaterialTypography = Typography(
    displayLarge = JackType.Title,
    displayMedium = JackType.Title,
    displaySmall = JackType.Title,
    headlineLarge = JackType.Title,
    headlineMedium = JackType.Title,
    headlineSmall = JackType.SheetTitle,
    titleLarge = JackType.BodyStrong,
    titleMedium = JackType.BodyStrong,
    titleSmall = JackType.BodyStrong,
    bodyLarge = JackType.Body,
    bodyMedium = JackType.Body,
    bodySmall = JackType.Small,
    labelLarge = JackType.BodyStrong,
    labelMedium = JackType.Small,
    labelSmall = JackType.Small,
)
