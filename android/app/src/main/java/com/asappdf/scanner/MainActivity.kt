package com.asappdf.scanner

import android.Manifest
import android.app.NativeActivity
import android.content.Intent
import android.content.pm.PackageManager
import android.content.res.Configuration
import android.net.Uri
import android.os.Bundle
import androidx.core.content.FileProvider
import java.io.File
import java.util.UUID

/**
 * Thin Android OS bridge hosting the Rust/Slint native library (`libasap_pdf_app.so`).
 * Extends NativeActivity to match Slint's `backend-android-activity-06` backend.
 * Contains zero business logic — only OS APIs without NDK equivalents:
 * - Runtime CAMERA permission request
 * - Gallery image import intent
 * - FileProvider PDF open / share intents
 * - System dark/light theme forwarding
 */
class MainActivity : NativeActivity() {

    companion object {
        private const val REQ_CAMERA_PERMISSION = 1001
        private const val REQ_GALLERY_PICK = 1002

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
        val granted = checkSelfPermission(Manifest.permission.CAMERA) ==
            PackageManager.PERMISSION_GRANTED
        if (granted) {
            nativeOnCameraPermission(true)
        } else {
            requestPermissions(arrayOf(Manifest.permission.CAMERA), REQ_CAMERA_PERMISSION)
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
        }
    }

    fun openGalleryPicker() {
        val intent = Intent(Intent.ACTION_GET_CONTENT).apply {
            type = "image/*"
            addCategory(Intent.CATEGORY_OPENABLE)
        }
        startActivityForResult(Intent.createChooser(intent, "Select Image"), REQ_GALLERY_PICK)
    }

    @Deprecated("NativeActivity uses platform onActivityResult")
    override fun onActivityResult(requestCode: Int, resultCode: Int, data: Intent?) {
        super.onActivityResult(requestCode, resultCode, data)
        if (requestCode == REQ_GALLERY_PICK && resultCode == RESULT_OK) {
            data?.data?.let { copyUriToOriginals(it) }
        }
    }

    fun openPdf(path: String) {
        val file = File(path)
        if (!file.exists()) return
        val uri = FileProvider.getUriForFile(this, "$packageName.fileprovider", file)
        val intent = Intent(Intent.ACTION_VIEW).apply {
            setDataAndType(uri, "application/pdf")
            addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
        }
        startActivity(Intent.createChooser(intent, "Open PDF"))
    }

    fun sharePdf(path: String) {
        val file = File(path)
        if (!file.exists()) return
        val uri = FileProvider.getUriForFile(this, "$packageName.fileprovider", file)
        val intent = Intent(Intent.ACTION_SEND).apply {
            type = "application/pdf"
            putExtra(Intent.EXTRA_STREAM, uri)
            addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
        }
        startActivity(Intent.createChooser(intent, "Share PDF"))
    }

    private fun copyUriToOriginals(uri: Uri) {
        val originalsDir = File(filesDir, "originals").apply { mkdirs() }
        val target = File(originalsDir, "${UUID.randomUUID()}.jpg")
        contentResolver.openInputStream(uri)?.use { input ->
            target.outputStream().use { output ->
                input.copyTo(output)
            }
            nativeOnImageImported(target.absolutePath)
        }
    }

    private fun reportSystemTheme(config: Configuration) {
        val isDark = (config.uiMode and Configuration.UI_MODE_NIGHT_MASK) ==
            Configuration.UI_MODE_NIGHT_YES
        nativeOnSystemThemeChanged(isDark)
    }
}
