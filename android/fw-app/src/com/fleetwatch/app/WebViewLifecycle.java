package com.fleetwatch.app;

import android.view.ViewGroup;
import android.view.ViewParent;
import android.webkit.WebView;
import android.webkit.WebViewClient;

/** Shared WebView teardown so Activities release renderer and client references cleanly. */
final class WebViewLifecycle {
    private WebViewLifecycle() {}

    static void destroy(WebView view) {
        if (view == null) return;
        ViewParent parent = view.getParent();
        if (parent instanceof ViewGroup) {
            ((ViewGroup) parent).removeView(view);
        }
        view.stopLoading();
        view.onPause();
        view.setWebChromeClient(null);
        view.setWebViewClient(new WebViewClient());
        view.removeAllViews();
        view.destroy();
    }
}
