package com.asappdf.scanner

import android.Manifest
import android.app.NativeActivity
import android.content.ActivityNotFoundException
import android.content.Intent
import android.content.pm.PackageManager
import android.content.res.Configuration
import android.net.Uri
import android.os.Bundle
import android.provider.MediaStore
import android.widget.Toast
import androidx.core.content.FileProvider
import java.io.File
import java.util.UUID

/**
 * Thin Android OS bridge hosting the Rust/Slint native library (`libasap_pdf_app.so`).
 * Extends NativeActivity to match Slint's `backend-android-activity-06` backend.
 * Contains zero business logic — only OS APIs without NDK equivalents:
 * - Runtime CAMERA permission request
 * - Camera capture intent (full-res JPEG into app-private originals/)
 * - Gallery image import intent
 * - FileProvider PDF open / share intents
 * - System dark/light theme forwarding
 */
class MainActivity : NativeActivity() {

    private var pendingCaptureFile: File? = null
    private var captureAfterPermission: Boolean = false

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
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        reportSystemTheme(resources.configuration)
    }

    override fun onConfigurationChanged(newConfig: Configuration) {
        super.onConfigurationChanged(newConfig)
        reportSystemTheme(newConfig)
    }

    fun requestCameraPermission() {
        runOnUiThread {
            val granted = checkSelfPermission(Manifest.permission.CAMERA) ==
                PackageManager.PERMISSION_GRANTED
            if (granted) {
                nativeOnCameraPermission(true)
            } else {
                requestPermissions(arrayOf(Manifest.permission.CAMERA), REQ_CAMERA_PERMISSION)
            }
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
            if (granted && captureAfterPermission) {
                captureAfterPermission = false
                launchCameraIntent()
            } else {
                captureAfterPermission = false
            }
        }
    }

    fun capturePhoto() {
        runOnUiThread {
            val granted = checkSelfPermission(Manifest.permission.CAMERA) ==
                PackageManager.PERMISSION_GRANTED
            if (!granted) {
                captureAfterPermission = true
                requestPermissions(arrayOf(Manifest.permission.CAMERA), REQ_CAMERA_PERMISSION)
                return@runOnUiThread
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
