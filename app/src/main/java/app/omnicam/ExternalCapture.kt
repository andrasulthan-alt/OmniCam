// SPDX-License-Identifier: GPL-3.0-or-later
// OmniCam — privacy-first open-source camera. Original code; see NOTICE.

package app.omnicam

import android.app.Activity
import app.omnicam.core.Core
import org.json.JSONObject
import android.content.ContentResolver
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.provider.MediaStore
import android.util.Size
import androidx.core.content.IntentCompat

/**
 * Supports ACTION_IMAGE_CAPTURE / ACTION_VIDEO_CAPTURE so other apps (chat, documents, forms)
 * can use OmniCam as a one-shot camera.
 *
 *  - With EXTRA_OUTPUT: the result is copied to that URI, then the copy in DCIM/OmniCam is deleted.
 *  - Photo without output: a thumbnail is returned in the "data" extra (the full photo stays in the gallery).
 *  - Video without output: the video URI is returned as data.
 */
class ExternalRequest(val video: Boolean, val output: Uri?) {
    companion object {
        fun from(intent: Intent?): ExternalRequest? {
            if (intent == null) return null
            val video = when (intent.action) {
                MediaStore.ACTION_IMAGE_CAPTURE -> false
                MediaStore.ACTION_VIDEO_CAPTURE -> true
                else -> return null
            }
            val out = IntentCompat.getParcelableExtra(intent, MediaStore.EXTRA_OUTPUT, Uri::class.java)
                ?: intent.clipData?.takeIf { it.itemCount > 0 }?.getItemAt(0)?.uri
            // Only the caller's own content:// URIs. A file:// URI could point at OmniCam's private data.
            return ExternalRequest(video, out?.takeIf { it.scheme == ContentResolver.SCHEME_CONTENT })
        }

        /**
         * Whether OmniCam may write the result to [uri] for another app. Never to OmniCam's own photos
         * or videos or its own providers, and refuse when that cannot be checked. Rules follow
         * GrapheneOS Camera's ForeignOutputUri (MIT).
         */
        fun outputAllowed(ctx: Context, uri: Uri): Boolean {
            // Android gathers the facts; the decision is made in the Rust core (privacy.rs)
            val auth = uri.authority
            val provider = auth?.let { runCatching { ctx.packageManager.resolveContentProvider(it, 0)?.packageName }.getOrNull() }
            val mediaOwner = if (auth == MediaStore.AUTHORITY && uri.userInfo == null && uri.port == -1) {
                // The caller's own entry is often still pending (hidden): include pending and trashed rows
                val args = android.os.Bundle().apply {
                    putInt(MediaStore.QUERY_ARG_MATCH_PENDING, MediaStore.MATCH_INCLUDE)
                    putInt(MediaStore.QUERY_ARG_MATCH_TRASHED, MediaStore.MATCH_INCLUDE)
                }
                runCatching {
                    ctx.contentResolver.query(uri, arrayOf(MediaStore.MediaColumns.OWNER_PACKAGE_NAME), args, null)
                        // A row without an owner is not OmniCam's: "" (allowed); a failed query stays null (refused)
                        ?.use { c -> if (c.moveToFirst()) (c.getString(0) ?: "") else null }
                }.getOrNull()
            } else null
            val facts = JSONObject()
                .put("scheme", uri.scheme ?: JSONObject.NULL)
                .put("authority", auth ?: JSONObject.NULL)
                .put("has_user_info", uri.userInfo != null)
                .put("port", uri.port)
                .put("provider_package", provider ?: JSONObject.NULL)
                .put("media_owner", mediaOwner ?: JSONObject.NULL)
                .put("own_package", ctx.packageName)
            return Core.outputAllowed(facts)
        }
    }
}

object ExternalCapture {
    /** Run on an IO thread. Returns (resultCode, result intent). */
    fun buildResult(ctx: Context, saved: Uri, r: ExternalRequest): Pair<Int, Intent> {
        val cr = ctx.contentResolver
        val result = Intent()
        val target = r.output
        if (target != null) {
            if (!ExternalRequest.outputAllowed(ctx, target)) return Activity.RESULT_CANCELED to result
            return try {
                cr.openInputStream(saved)!!.use { input ->
                    val out = runCatching { cr.openOutputStream(target, "wt") }.getOrNull()
                        ?: cr.openOutputStream(target, "w")
                    out!!.use { input.copyTo(it) }
                }
                runCatching { cr.delete(saved, null, null) }
                result.data = target
                Activity.RESULT_OK to result
            } catch (e: Exception) {
                Activity.RESULT_CANCELED to result
            }
        }
        if (r.video) {
            result.data = saved
        } else {
            runCatching { cr.loadThumbnail(saved, Size(256, 256), null) }.getOrNull()   // must fit the ~1 MB result limit
                ?.let { result.putExtra("data", it) }
            result.data = saved
        }
        result.addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)   // the caller may open the returned file
        return Activity.RESULT_OK to result
    }
}
