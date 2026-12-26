package com.fleetwatch.app;

import android.app.Activity;
import android.content.ActivityNotFoundException;
import android.content.ClipData;
import android.content.Intent;
import android.net.Uri;
import android.provider.MediaStore;
import android.webkit.WebChromeClient;

/** File chooser intent builder and result URI extractor for MainActivity's WebView. */
final class FileChooserHelper {
    private static final String ACTION_PICK_IMAGES = "android.provider.action.PICK_IMAGES";
    private static final String EXTRA_PICK_IMAGES_MAX = "android.provider.extra.PICK_IMAGES_MAX";
    private static final int PHOTO_PICKER_MAX_ITEMS = 10;

    private FileChooserHelper() {}

    static boolean isImageOnlyChooser(WebChromeClient.FileChooserParams params) {
        if (params == null) {
            return false;
        }
        String[] accept = params.getAcceptTypes();
        if (accept == null || accept.length == 0) {
            return false;
        }
        boolean hasImage = false;
        boolean hasNonImage = false;
        for (String raw : accept) {
            if (raw == null) {
                continue;
            }
            String trimmed = raw.trim();
            if (trimmed.isEmpty()) {
                continue;
            }
            if (trimmed.startsWith("image/")) {
                hasImage = true;
            } else {
                hasNonImage = true;
            }
        }
        return hasImage && !hasNonImage;
    }

    static boolean launch(Activity activity, WebChromeClient.FileChooserParams params, int requestCode) {
        boolean allowMultiple = params == null
                || params.getMode() == WebChromeClient.FileChooserParams.MODE_OPEN_MULTIPLE;
        boolean imageOnly = isImageOnlyChooser(params);
        if (imageOnly) {
            // Prefer Android's native Photo Picker (same photo library sheet used by T3 / Chrome).
            Intent photoPicker = new Intent(ACTION_PICK_IMAGES);
            photoPicker.setType("image/*");
            if (allowMultiple) {
                photoPicker.putExtra(EXTRA_PICK_IMAGES_MAX, PHOTO_PICKER_MAX_ITEMS);
            }
            try {
                activity.startActivityForResult(photoPicker, requestCode);
                return true;
            } catch (ActivityNotFoundException | SecurityException ignored) {
                // The Photo Picker may be missing or blocked by profile policy.
            }

            Intent galleryPicker = new Intent(
                    Intent.ACTION_PICK,
                    MediaStore.Images.Media.EXTERNAL_CONTENT_URI);
            galleryPicker.setType("image/*");
            if (allowMultiple) {
                galleryPicker.putExtra(Intent.EXTRA_ALLOW_MULTIPLE, true);
            }
            try {
                activity.startActivityForResult(galleryPicker, requestCode);
                return true;
            } catch (ActivityNotFoundException | SecurityException ignored) {
                // Fall back to ACTION_OPEN_DOCUMENT below.
            }
        }

        Intent docIntent = buildIntent(params);
        try {
            activity.startActivityForResult(docIntent, requestCode);
            return true;
        } catch (ActivityNotFoundException | SecurityException ignored) {
            return false;
        }
    }

    private static Intent buildIntent(WebChromeClient.FileChooserParams params) {
        Intent intent = new Intent(Intent.ACTION_OPEN_DOCUMENT);
        intent.addCategory(Intent.CATEGORY_OPENABLE);
        boolean allowMultiple = params == null
                || params.getMode() == WebChromeClient.FileChooserParams.MODE_OPEN_MULTIPLE;
        intent.setType(isImageOnlyChooser(params) ? "image/*" : "*/*");
        if (allowMultiple) {
            intent.putExtra(Intent.EXTRA_ALLOW_MULTIPLE, true);
        }
        return intent;
    }

    static Uri[] extractUris(int resultCode, Intent data) {
        if (resultCode != Activity.RESULT_OK || data == null) {
            return null;
        }
        ClipData clip = data.getClipData();
        if (clip != null && clip.getItemCount() > 0) {
            int count = clip.getItemCount();
            java.util.ArrayList<Uri> uris = new java.util.ArrayList<>(count);
            for (int i = 0; i < count; i++) {
                Uri u = clip.getItemAt(i).getUri();
                if (u != null) {
                    uris.add(u);
                }
            }
            return uris.isEmpty() ? null : uris.toArray(new Uri[0]);
        }
        Uri single = data.getData();
        return single != null ? new Uri[] { single } : null;
    }
}
