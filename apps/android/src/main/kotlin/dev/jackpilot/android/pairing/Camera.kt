package dev.jackpilot.android.pairing

import android.annotation.SuppressLint
import android.content.Context
import android.graphics.ImageFormat
import android.hardware.camera2.CameraAccessException
import android.hardware.camera2.CameraCaptureSession
import android.hardware.camera2.CameraCharacteristics
import android.hardware.camera2.CameraDevice
import android.hardware.camera2.CameraManager
import android.hardware.camera2.CaptureRequest
import android.hardware.camera2.params.OutputConfiguration
import android.hardware.camera2.params.SessionConfiguration
import android.media.ImageReader
import android.os.Handler
import android.os.HandlerThread
import android.util.Log
import android.util.Size
import android.view.Surface
import android.view.SurfaceHolder
import androidx.compose.foundation.AndroidExternalSurface
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.unit.IntSize
import java.util.concurrent.Executor
import kotlin.math.abs
import kotlinx.coroutines.awaitCancellation

/**
 * Shows what the camera sees, and calls [onText] with each QR code in it, again and again. The camera
 * is off as soon as this leaves the screen. Needs the permission.
 */
@Composable
internal fun CameraPreview(
    onText: (String) -> Unit,
    onFail: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val context = LocalContext.current
    val text by rememberUpdatedState(onText)
    val fail by rememberUpdatedState(onFail)
    val camera = remember { runCatching { BackCamera.find(context) }.getOrNull() }
    if (camera == null) {
        LaunchedEffect(Unit) { fail() }
        return
    }
    val quarterTurns = LocalView.current.display?.rotation ?: Surface.ROTATION_0
    val isTurned = (camera.sensorDegrees / 90 + quarterTurns) % 2 != 0
    val (width, height) = camera.size.run { width to height }
    AndroidExternalSurface(
        modifier = modifier.aspectRatio(
            if (isTurned) height.toFloat() / width else width.toFloat() / height,
        ),
        surfaceSize = IntSize(width, height),
        isSecure = true,
    ) {
        onSurface { surface, _, _ ->
            val scanner = Scanner(context, camera, surface, { text(it) }, { fail() })
            try {
                scanner.start()
                awaitCancellation()
            } finally {
                scanner.close()
            }
        }
    }
}

/** @property size of the pictures, before they are turned upright */
private class BackCamera(val id: String, val size: Size, val sensorDegrees: Int, val focuses: Boolean) {
    companion object {
        /** Enough to read a code from an arm's length, and quick to search. */
        private const val PIXELS = 1280 * 720

        fun find(context: Context): BackCamera? {
            val manager = context.getSystemService(CameraManager::class.java)
            for (id in manager.cameraIdList) {
                val about = manager.getCameraCharacteristics(id)
                val facing = about[CameraCharacteristics.LENS_FACING]
                val outputs = about[CameraCharacteristics.SCALER_STREAM_CONFIGURATION_MAP]
                if (facing != CameraCharacteristics.LENS_FACING_BACK || outputs == null) continue
                val shown = outputs.getOutputSizes(SurfaceHolder::class.java).orEmpty().toSet()
                val size = outputs.getOutputSizes(ImageFormat.YUV_420_888).orEmpty()
                    .filter { it in shown }
                    .minByOrNull { abs(it.width * it.height - PIXELS) }
                    ?: continue
                val focus = about[CameraCharacteristics.CONTROL_AF_AVAILABLE_MODES]
                return BackCamera(
                    id,
                    size,
                    about[CameraCharacteristics.SENSOR_ORIENTATION] ?: 90,
                    focus?.contains(CaptureRequest.CONTROL_AF_MODE_CONTINUOUS_PICTURE) == true,
                )
            }
            return null
        }
    }
}

/**
 * Reads the pictures in memory, one at a time, on a thread of its own. None is ever stored.
 *
 * [onText] and [onFail] are called on the main thread, and not after [close].
 */
private class Scanner(
    context: Context,
    private val camera: BackCamera,
    private val preview: Surface,
    private val onText: (String) -> Unit,
    private val onFail: () -> Unit,
) : AutoCloseable {
    private val manager = context.getSystemService(CameraManager::class.java)
    private val main = Handler(context.mainLooper)
    private val thread = HandlerThread("camera").apply { start() }
    private val handler = Handler(thread.looper)

    /** Still runs what comes after [close], or a camera that opens too late would stay open. */
    private val executor = Executor { if (!handler.post(it)) it.run() }
    private val reader = QrReader()
    private val pictures =
        ImageReader.newInstance(camera.size.width, camera.size.height, ImageFormat.YUV_420_888, 2)

    /** Only on the camera's thread. */
    private var device: CameraDevice? = null

    @Volatile
    private var isClosed = false

    // The screen opens only with the permission. If it is taken away, Android ends the process.
    @SuppressLint("MissingPermission")
    fun start() {
        pictures.setOnImageAvailableListener({ look() }, handler)
        attempt { manager.openCamera(camera.id, executor, deviceEvents) }
    }

    override fun close() {
        isClosed = true
        handler.post {
            device?.close()
            pictures.close()
        }
        thread.quitSafely()
    }

    private fun look() {
        if (isClosed) return
        val text = pictures.acquireLatestImage()?.use { picture ->
            val brightness = picture.planes[0]
            reader.read(brightness.buffer, picture.width, picture.height, brightness.rowStride)
        } ?: return
        main.post { if (!isClosed) onText(text) }
    }

    private val deviceEvents = object : CameraDevice.StateCallback() {
        override fun onOpened(opened: CameraDevice) {
            if (isClosed) return opened.close()
            device = opened
            attempt {
                val outputs = listOf(preview, pictures.surface).map(::OutputConfiguration)
                opened.createCaptureSession(
                    SessionConfiguration(
                        SessionConfiguration.SESSION_REGULAR, outputs, executor, sessionEvents,
                    ),
                )
            }
        }

        override fun onDisconnected(lost: CameraDevice) = fail("another app has it")

        override fun onError(broken: CameraDevice, error: Int) = fail("error $error")
    }

    private val sessionEvents = object : CameraCaptureSession.StateCallback() {
        override fun onConfigured(session: CameraCaptureSession) {
            if (isClosed) return
            attempt {
                val request = session.device.createCaptureRequest(CameraDevice.TEMPLATE_PREVIEW)
                request.addTarget(preview)
                request.addTarget(pictures.surface)
                if (camera.focuses) {
                    request[CaptureRequest.CONTROL_AF_MODE] =
                        CaptureRequest.CONTROL_AF_MODE_CONTINUOUS_PICTURE
                }
                session.setRepeatingRequest(request.build(), null, null)
            }
        }

        override fun onConfigureFailed(session: CameraCaptureSession) = fail("no session")
    }

    private fun attempt(action: () -> Unit) {
        try {
            action()
        } catch (e: CameraAccessException) {
            fail("reason ${e.reason}")
        } catch (e: SecurityException) {
            fail(e.javaClass.name)
        } catch (e: IllegalStateException) {
            // The camera or the surface has gone away in the meantime.
            fail(e.javaClass.name)
        } catch (e: IllegalArgumentException) {
            fail(e.javaClass.name)
        }
    }

    private fun fail(why: String) {
        if (isClosed) return
        Log.w("JackPairing", "no camera: $why")
        main.post { if (!isClosed) onFail() }
    }
}
