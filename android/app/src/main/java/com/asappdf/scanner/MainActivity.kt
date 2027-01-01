package com.asappdf.scanner

import android.Manifest
import android.annotation.SuppressLint
import android.app.NativeActivity
import android.content.ActivityNotFoundException
import android.content.Intent
import android.content.pm.PackageManager
import android.content.res.Configuration
import android.graphics.ImageFormat
import android.hardware.camera2.CameraAccessException
import android.hardware.camera2.CameraCaptureSession
import android.hardware.camera2.CameraCharacteristics
import android.hardware.camera2.CameraDevice
import android.hardware.camera2.CameraManager
import android.hardware.camera2.CameraMetadata
import android.hardware.camera2.CaptureRequest
import android.media.Image
import android.media.ImageReader
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.HandlerThread
import android.provider.MediaStore
import android.util.Size
import android.view.WindowInsets
import android.widget.Toast
import androidx.core.content.FileProvider
import java.io.File
import java.util.UUID
import java.util.concurrent.atomic.AtomicBoolean
import kotlin.math.abs

/**
 * Thin Android OS bridge hosting the Rust/Slint native library (`libasap_pdf_app.so`).
 * Extends NativeActivity to match Slint's `backend-android-activity-06` backend.
 * Handles only OS APIs without NDK equivalents:
 * - Runtime CAMERA permission request
 * - Camera2 live preview stream (YUV_420_888 -> RGBA) & high-res JPEG capture
 * - Torch / lens switching
 * - Gallery image import intent
 * - FileProvider PDF open / share intents
 * - System dark/light theme & system bar insets forwarding
 */
class MainActivity : NativeActivity() {

    private var pendingCaptureFile: File? = null
    private var captureAfterPermission: Boolean = false
    private var startPreviewAfterPermission: Boolean = false
    private var previewWanted: Boolean = false

    private var cameraThread: HandlerThread? = null
    private var cameraHandler: Handler? = null
    private var cameraDevice: CameraDevice? = null
    private var captureSession: CameraCaptureSession? = null
    private var previewReader: ImageReader? = null
    private var captureReader: ImageReader? = null
    private var useFrontCamera: Boolean = false
    private var torchEnabled: Boolean = false
    private var sensorOrientation: Int = 90
    private var rgbaBuffer: ByteArray = ByteArray(0)
    private val frameBusy = AtomicBoolean(false)
    private val captureInProgress = AtomicBoolean(false)

    companion object {
        private const val REQ_CAMERA_PERMISSION = 1001
        private const val REQ_GALLERY_PICK = 1002
        private const val REQ_CAMERA_CAPTURE = 1003

        init {
            System.loadLibrary("asap_pdf_app")
        }

        @JvmStatic
        external fun nativeOnImageImported(path: String)

        @JvmStatic
        external fun nativeOnCameraPermission(granted: Boolean)

        @JvmStatic
        external fun nativeOnSystemThemeChanged(isDark: Boolean)

        @JvmStatic
        external fun nativeOnSystemInsets(topDp: Float, bottomDp: Float)

        @JvmStatic
        external fun nativeOnCameraFrame(rgba: ByteArray, width: Int, height: Int)
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        reportSystemTheme(resources.configuration)
        observeSystemInsets()
    }

    override fun onResume() {
        super.onResume()
        if (previewWanted && hasCameraPermission()) {
            openCameraInternal()
        }
    }

    override fun onPause() {
        closeCameraInternal()
        super.onPause()
    }

    override fun onDestroy() {
        closeCameraInternal()
        stopCameraThread()
        super.onDestroy()
    }

    override fun onConfigurationChanged(newConfig: Configuration) {
        super.onConfigurationChanged(newConfig)
        reportSystemTheme(newConfig)
    }

    private fun observeSystemInsets() {
        window.decorView.setOnApplyWindowInsetsListener { _, insets ->
            val density = resources.displayMetrics.density.coerceAtLeast(1f)
            val topPx: Int
            val bottomPx: Int
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                val bars = insets.getInsets(
                    WindowInsets.Type.statusBars() or
                        WindowInsets.Type.navigationBars() or
                        WindowInsets.Type.displayCutout()
                )
                topPx = bars.top
                bottomPx = bars.bottom
            } else {
                @Suppress("DEPRECATION")
                topPx = insets.systemWindowInsetTop
                @Suppress("DEPRECATION")
                bottomPx = insets.systemWindowInsetBottom
            }
            nativeOnSystemInsets(topPx / density, bottomPx / density)
            insets
        }
        window.decorView.requestApplyInsets()
    }

    private fun hasCameraPermission(): Boolean =
        checkSelfPermission(Manifest.permission.CAMERA) == PackageManager.PERMISSION_GRANTED

    fun requestCameraPermission() {
        runOnUiThread {
            if (hasCameraPermission()) {
                nativeOnCameraPermission(true)
            } else {
                requestPermissions(arrayOf(Manifest.permission.CAMERA), REQ_CAMERA_PERMISSION)
            }
        }
    }

    fun startCameraPreview() {
        runOnUiThread {
            previewWanted = true
            if (!hasCameraPermission()) {
                startPreviewAfterPermission = true
                requestPermissions(arrayOf(Manifest.permission.CAMERA), REQ_CAMERA_PERMISSION)
                return@runOnUiThread
            }
            openCameraInternal()
        }
    }

    fun stopCameraPreview() {
        runOnUiThread {
            previewWanted = false
            closeCameraInternal()
        }
    }

    fun switchCamera() {
        runOnUiThread {
            useFrontCamera = !useFrontCamera
            if (useFrontCamera) {
                torchEnabled = false
            }
            if (previewWanted && hasCameraPermission()) {
                closeCameraInternal()
                openCameraInternal()
            }
        }
    }

    fun setTorchEnabled(enabled: Boolean) {
        runOnUiThread {
            torchEnabled = if (useFrontCamera) false else enabled
            updatePreviewRepeatingRequest()
        }
    }

    override fun onRequestPermissionsResult(
        requestCode: Int,
        permissions: Array<out String>,
        grantResults: IntArray
    ) {
        super.onRequestPermissionsResult(requestCode, permissions, grantResults)
        if (requestCode == REQ_CAMERA_PERMISSION) {
            val granted = grantResults.isNotEmpty() &&
                grantResults[0] == PackageManager.PERMISSION_GRANTED
            nativeOnCameraPermission(granted)
            val wantPreview = startPreviewAfterPermission
            val wantCapture = captureAfterPermission
            startPreviewAfterPermission = false
            captureAfterPermission = false
            if (granted) {
                if (wantPreview || previewWanted) {
                    openCameraInternal()
                }
                if (wantCapture) {
                    capturePhoto()
                }
            }
        }
    }

    private fun ensureCameraThread(): Handler {
        var thread = cameraThread
        if (thread == null || !thread.isAlive) {
            thread = HandlerThread("asap-camera").also { it.start() }
            cameraThread = thread
            cameraHandler = Handler(thread.looper)
        }
        return cameraHandler!!
    }

    private fun stopCameraThread() {
        cameraThread?.quitSafely()
        cameraThread = null
        cameraHandler = null
    }

    @SuppressLint("MissingPermission")
    private fun openCameraInternal() {
        if (cameraDevice != null || !hasCameraPermission()) return
        val handler = ensureCameraThread()
        val manager = getSystemService(CAMERA_SERVICE) as CameraManager
        try {
            val desiredFacing = if (useFrontCamera) {
                CameraCharacteristics.LENS_FACING_FRONT
            } else {
                CameraCharacteristics.LENS_FACING_BACK
            }
            var chosenId: String? = null
            var chosenChars: CameraCharacteristics? = null
            for (id in manager.cameraIdList) {
                val chars = manager.getCameraCharacteristics(id)
                if (chars.get(CameraCharacteristics.LENS_FACING) == desiredFacing) {
                    chosenId = id
                    chosenChars = chars
                    break
                }
            }
            if (chosenId == null) {
                chosenId = manager.cameraIdList.firstOrNull() ?: return
                chosenChars = manager.getCameraCharacteristics(chosenId)
            }
            sensorOrientation = chosenChars?.get(CameraCharacteristics.SENSOR_ORIENTATION) ?: 90
            val streamMap = chosenChars?.get(CameraCharacteristics.SCALER_STREAM_CONFIGURATION_MAP)
                ?: return

            val previewSize = choosePreviewSize(
                streamMap.getOutputSizes(ImageFormat.YUV_420_888) ?: arrayOf(Size(640, 480))
            )
            val captureSize = chooseCaptureSize(
                streamMap.getOutputSizes(ImageFormat.JPEG) ?: arrayOf(Size(1920, 1080))
            )

            previewReader?.close()
            captureReader?.close()

            previewReader = ImageReader.newInstance(
                previewSize.width,
                previewSize.height,
                ImageFormat.YUV_420_888,
                2
            ).apply {
                setOnImageAvailableListener({ reader ->
                    val image = reader.acquireLatestImage() ?: return@setOnImageAvailableListener
                    try {
                        if (frameBusy.compareAndSet(false, true)) {
                            try {
                                dispatchYuvFrame(image)
                            } finally {
                                frameBusy.set(false)
                            }
                        }
                    } finally {
                        image.close()
                    }
                }, handler)
            }

            captureReader = ImageReader.newInstance(
                captureSize.width,
                captureSize.height,
                ImageFormat.JPEG,
                2
            ).apply {
                setOnImageAvailableListener({ reader ->
                    val image = reader.acquireLatestImage() ?: return@setOnImageAvailableListener
                    try {
                        val buffer = image.planes[0].buffer
                        val bytes = ByteArray(buffer.remaining())
                        buffer.get(bytes)
                        val originalsDir = File(filesDir, "originals").apply { mkdirs() }
                        val target = File(originalsDir, "scan_${UUID.randomUUID()}.jpg")
                        target.writeBytes(bytes)
                        nativeOnImageImported(target.absolutePath)
                    } catch (e: Exception) {
                        runOnUiThread {
                            Toast.makeText(
                                this@MainActivity,
                                "Capture save failed: ${e.message}",
                                Toast.LENGTH_SHORT
                            ).show()
                        }
                    } finally {
                        image.close()
                        captureInProgress.set(false)
                    }
                }, handler)
            }

            manager.openCamera(chosenId, object : CameraDevice.StateCallback() {
                override fun onOpened(device: CameraDevice) {
                    if (!previewWanted) {
                        device.close()
                        return
                    }
                    cameraDevice = device
                    createPreviewSession(device, handler)
                }

                override fun onDisconnected(device: CameraDevice) {
                    device.close()
                    if (cameraDevice === device) {
                        cameraDevice = null
                    }
                }

                override fun onError(device: CameraDevice, error: Int) {
                    device.close()
                    if (cameraDevice === device) {
                        cameraDevice = null
                    }
                    runOnUiThread {
                        Toast.makeText(
                            this@MainActivity,
                            "Camera error ($error)",
                            Toast.LENGTH_SHORT
                        ).show()
                    }
                }
            }, handler)
        } catch (e: CameraAccessException) {
            Toast.makeText(this, "Camera unavailable: ${e.message}", Toast.LENGTH_SHORT).show()
        } catch (e: Exception) {
            Toast.makeText(this, "Camera start failed: ${e.message}", Toast.LENGTH_SHORT).show()
        }
    }

    private fun createPreviewSession(device: CameraDevice, handler: Handler) {
        val pSurface = previewReader?.surface ?: return
        val cSurface = captureReader?.surface ?: return
        try {
            @Suppress("DEPRECATION")
            device.createCaptureSession(
                listOf(pSurface, cSurface),
                object : CameraCaptureSession.StateCallback() {
                    override fun onConfigured(session: CameraCaptureSession) {
                        if (cameraDevice == null || !previewWanted) {
                            session.close()
                            return
                        }
                        captureSession = session
                        updatePreviewRepeatingRequest()
                    }

                    override fun onConfigureFailed(session: CameraCaptureSession) {
                        runOnUiThread {
                            Toast.makeText(
                                this@MainActivity,
                                "Camera preview configuration failed",
                                Toast.LENGTH_SHORT
                            ).show()
                        }
                    }
                },
                handler
            )
        } catch (_: Exception) {
            closeCameraInternal()
        }
    }

    private fun updatePreviewRepeatingRequest() {
        val device = cameraDevice ?: return
        val session = captureSession ?: return
        val pSurface = previewReader?.surface ?: return
        val handler = cameraHandler ?: return
        try {
            val builder = device.createCaptureRequest(CameraDevice.TEMPLATE_PREVIEW).apply {
                addTarget(pSurface)
                set(
                    CaptureRequest.CONTROL_AF_MODE,
                    CaptureRequest.CONTROL_AF_MODE_CONTINUOUS_PICTURE
                )
                set(CaptureRequest.CONTROL_AE_MODE, CaptureRequest.CONTROL_AE_MODE_ON)
                set(
                    CaptureRequest.FLASH_MODE,
                    if (torchEnabled && !useFrontCamera) {
                        CaptureRequest.FLASH_MODE_TORCH
                    } else {
                        CaptureRequest.FLASH_MODE_OFF
                    }
                )
            }
            session.setRepeatingRequest(builder.build(), null, handler)
        } catch (_: Exception) {
        }
    }

    private fun closeCameraInternal() {
        try {
            captureSession?.close()
        } catch (_: Exception) {
        }
        captureSession = null
        try {
            cameraDevice?.close()
        } catch (_: Exception) {
        }
        cameraDevice = null
        try {
            previewReader?.close()
        } catch (_: Exception) {
        }
        previewReader = null
        try {
            captureReader?.close()
        } catch (_: Exception) {
        }
        captureReader = null
        captureInProgress.set(false)
    }

    private fun choosePreviewSize(sizes: Array<Size>): Size {
        val targetW = 640
        val targetH = 480
        val bounded = sizes.filter { it.width <= 800 && it.height <= 640 }
        val pool = if (bounded.isNotEmpty()) bounded else sizes.toList()
        return pool.minByOrNull { abs(it.width - targetW) + abs(it.height - targetH) }
            ?: Size(640, 480)
    }

    private fun chooseCaptureSize(sizes: Array<Size>): Size {
        val reasonable = sizes.filter { it.width <= 3264 && it.height <= 2448 }
        val pool = if (reasonable.isNotEmpty()) reasonable else sizes.toList()
        return pool.maxByOrNull { it.width.toLong() * it.height.toLong() } ?: Size(1920, 1080)
    }

    private fun dispatchYuvFrame(image: Image) {
        val srcW = image.width
        val srcH = image.height
        val yPlane = image.planes[0]
        val uPlane = image.planes[1]
        val vPlane = image.planes[2]

        val yBuf = yPlane.buffer
        val uBuf = uPlane.buffer
        val vBuf = vPlane.buffer

        val yRowStride = yPlane.rowStride
        val yPixelStride = yPlane.pixelStride
        val uRowStride = uPlane.rowStride
        val uPixelStride = uPlane.pixelStride
        val vRowStride = vPlane.rowStride
        val vPixelStride = vPlane.pixelStride

        val rot = ((sensorOrientation % 360) + 360) % 360
        val outW = if (rot == 90 || rot == 270) srcH else srcW
        val outH = if (rot == 90 || rot == 270) srcW else srcH
        val needed = outW * outH * 4
        if (rgbaBuffer.size != needed) {
            rgbaBuffer = ByteArray(needed)
        }
        val out = rgbaBuffer
        val mirror = useFrontCamera

        for (sy in 0 until srcH) {
            val yRowOff = sy * yRowStride
            val uvRowOff = (sy shr 1) * uRowStride
            val vvRowOff = (sy shr 1) * vRowStride
            for (sx in 0 until srcW) {
                val yIdx = yRowOff + sx * yPixelStride
                val uvX = sx shr 1
                val uIdx = uvRowOff + uvX * uPixelStride
                val vIdx = vvRowOff + uvX * vPixelStride

                val yVal = (yBuf.get(yIdx).toInt() and 0xFF)
                val uVal = (uBuf.get(uIdx).toInt() and 0xFF) - 128
                val vVal = (vBuf.get(vIdx).toInt() and 0xFF) - 128

                var r = (yVal + (1.370705f * vVal)).toInt()
                var g = (yVal - (0.337633f * uVal) - (0.698001f * vVal)).toInt()
                var b = (yVal + (1.732446f * uVal)).toInt()

                if (r < 0) r = 0 else if (r > 255) r = 255
                if (g < 0) g = 0 else if (g > 255) g = 255
                if (b < 0) b = 0 else if (b > 255) b = 255

                var dx: Int
                var dy: Int
                when (rot) {
                    90 -> {
                        dx = srcH - 1 - sy
                        dy = sx
                    }
                    180 -> {
                        dx = srcW - 1 - sx
                        dy = srcH - 1 - sy
                    }
                    270 -> {
                        dx = sy
                        dy = srcW - 1 - sx
                    }
                    else -> {
                        dx = sx
                        dy = sy
                    }
                }
                if (mirror) {
                    dx = outW - 1 - dx
                }
                val dstIdx = (dy * outW + dx) * 4
                out[dstIdx] = r.toByte()
                out[dstIdx + 1] = g.toByte()
                out[dstIdx + 2] = b.toByte()
                out[dstIdx + 3] = 0xFF.toByte()
            }
        }

        nativeOnCameraFrame(out, outW, outH)
    }

    fun capturePhoto() {
        runOnUiThread {
            if (!hasCameraPermission()) {
                captureAfterPermission = true
                requestPermissions(arrayOf(Manifest.permission.CAMERA), REQ_CAMERA_PERMISSION)
                return@runOnUiThread
            }
            val device = cameraDevice
            val session = captureSession
            val cSurface = captureReader?.surface
            val handler = cameraHandler
            if (device != null && session != null && cSurface != null && handler != null) {
                if (!captureInProgress.compareAndSet(false, true)) return@runOnUiThread
                try {
                    val jpegRotation = if (useFrontCamera) {
                        (sensorOrientation + 360) % 360
                    } else {
                        sensorOrientation % 360
                    }
                    val builder = device.createCaptureRequest(CameraDevice.TEMPLATE_STILL_CAPTURE).apply {
                        addTarget(cSurface)
                        set(
                            CaptureRequest.CONTROL_AF_MODE,
                            CaptureRequest.CONTROL_AF_MODE_CONTINUOUS_PICTURE
                        )
                        set(CaptureRequest.CONTROL_MODE, CameraMetadata.CONTROL_MODE_AUTO)
                        set(CaptureRequest.JPEG_ORIENTATION, jpegRotation)
                        set(CaptureRequest.JPEG_QUALITY, 92.toByte())
                        set(
                            CaptureRequest.FLASH_MODE,
                            if (torchEnabled && !useFrontCamera) {
                                CaptureRequest.FLASH_MODE_SINGLE
                            } else {
                                CaptureRequest.FLASH_MODE_OFF
                            }
                        )
                    }
                    session.capture(builder.build(), null, handler)
                    return@runOnUiThread
                } catch (_: Exception) {
                    captureInProgress.set(false)
                }
            }
            launchCameraIntent()
        }
    }

    private fun launchCameraIntent() {
        try {
            val originalsDir = File(filesDir, "originals").apply { mkdirs() }
            val photoFile = File(originalsDir, "scan_${UUID.randomUUID()}.jpg")
            pendingCaptureFile = photoFile
            val photoUri = FileProvider.getUriForFile(this, "$packageName.fileprovider", photoFile)
            val intent = Intent(MediaStore.ACTION_IMAGE_CAPTURE).apply {
                putExtra(MediaStore.EXTRA_OUTPUT, photoUri)
                addFlags(Intent.FLAG_GRANT_WRITE_URI_PERMISSION or Intent.FLAG_GRANT_READ_URI_PERMISSION)
            }
            startActivityForResult(intent, REQ_CAMERA_CAPTURE)
        } catch (_: ActivityNotFoundException) {
            pendingCaptureFile = null
            Toast.makeText(this, "No camera app available", Toast.LENGTH_SHORT).show()
        } catch (e: Exception) {
            pendingCaptureFile = null
            Toast.makeText(this, "Camera launch failed: ${e.message}", Toast.LENGTH_SHORT).show()
        }
    }

    fun openGalleryPicker() {
        runOnUiThread {
            try {
                val intent = Intent(Intent.ACTION_GET_CONTENT).apply {
                    type = "image/*"
                    addCategory(Intent.CATEGORY_OPENABLE)
                }
                startActivityForResult(
                    Intent.createChooser(intent, "Select Image"),
                    REQ_GALLERY_PICK
                )
            } catch (_: ActivityNotFoundException) {
                Toast.makeText(this, "No gallery app available", Toast.LENGTH_SHORT).show()
            }
        }
    }

    @Deprecated("NativeActivity uses platform onActivityResult")
    override fun onActivityResult(requestCode: Int, resultCode: Int, data: Intent?) {
        super.onActivityResult(requestCode, resultCode, data)
        when (requestCode) {
            REQ_GALLERY_PICK -> {
                if (resultCode == RESULT_OK) {
                    data?.data?.let { copyUriToOriginals(it) }
                }
            }
            REQ_CAMERA_CAPTURE -> {
                val captured = pendingCaptureFile
                pendingCaptureFile = null
                if (resultCode == RESULT_OK && captured != null && captured.exists() && captured.length() > 0L) {
                    nativeOnImageImported(captured.absolutePath)
                } else {
                    captured?.delete()
                }
            }
        }
    }

    fun openPdf(path: String) {
        runOnUiThread {
            val file = File(path)
            if (!file.exists()) {
                Toast.makeText(this, "PDF file not found", Toast.LENGTH_SHORT).show()
                return@runOnUiThread
            }
            try {
                val uri = FileProvider.getUriForFile(this, "$packageName.fileprovider", file)
                val intent = Intent(Intent.ACTION_VIEW).apply {
                    setDataAndType(uri, "application/pdf")
                    addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
                }
                startActivity(Intent.createChooser(intent, "Open PDF"))
            } catch (_: ActivityNotFoundException) {
                Toast.makeText(this, "No PDF viewer installed", Toast.LENGTH_SHORT).show()
            }
        }
    }

    fun sharePdf(path: String) {
        runOnUiThread {
            val file = File(path)
            if (!file.exists()) {
                Toast.makeText(this, "PDF file not found", Toast.LENGTH_SHORT).show()
                return@runOnUiThread
            }
            try {
                val uri = FileProvider.getUriForFile(this, "$packageName.fileprovider", file)
                val intent = Intent(Intent.ACTION_SEND).apply {
                    type = "application/pdf"
                    putExtra(Intent.EXTRA_STREAM, uri)
                    addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
                }
                startActivity(Intent.createChooser(intent, "Share PDF"))
            } catch (_: ActivityNotFoundException) {
                Toast.makeText(this, "No app available to share PDF", Toast.LENGTH_SHORT).show()
            }
        }
    }

    private fun copyUriToOriginals(uri: Uri) {
        try {
            val originalsDir = File(filesDir, "originals").apply { mkdirs() }
            val target = File(originalsDir, "${UUID.randomUUID()}.jpg")
            contentResolver.openInputStream(uri)?.use { input ->
                target.outputStream().use { output ->
                    input.copyTo(output)
                }
                nativeOnImageImported(target.absolutePath)
            }
        } catch (e: Exception) {
            Toast.makeText(this, "Import failed: ${e.message}", Toast.LENGTH_SHORT).show()
        }
    }

    private fun reportSystemTheme(config: Configuration) {
        val isDark = (config.uiMode and Configuration.UI_MODE_NIGHT_MASK) ==
            Configuration.UI_MODE_NIGHT_YES
        nativeOnSystemThemeChanged(isDark)
    }
}
