package com.fleetwatch.app;

import android.app.Activity;
import android.content.Context;
import android.view.ViewGroup;
import android.view.ViewParent;
import android.webkit.WebView;
import android.webkit.WebViewClient;

import java.util.WeakHashMap;

/** Shared WebView teardown so Activities release renderer and client references cleanly. */
final class WebViewLifecycle {
    // UI thread only. Each dashboard Activity creates one WebView with itself as the context.
    private static final WeakHashMap<Context, WebShell> SHELLS = new WeakHashMap<>();

    private WebViewLifecycle() {}

    static void bind(Activity owner, WebShell shell) {
        WebShell previous = SHELLS.put(owner, shell);
        if (previous != null) previous.dispose();
    }

    private static void detach(WebView view) {
        WebShell shell = SHELLS.remove(view.getContext());
        if (shell != null) shell.dispose();
        ViewParent parent = view.getParent();
        if (parent instanceof ViewGroup) {
            ((ViewGroup) parent).removeView(view);
        }
    }

    private static final WebViewRecovery.RetryWindow RETRIES = new WebViewRecovery.RetryWindow();

    static void recover(Activity activity) {
        if (activity.isFinishing() || activity.isDestroyed()) return;
        if (RETRIES.allow(android.os.SystemClock.elapsedRealtime())) {
            activity.recreate();
            return;
        }
        android.widget.Button retry = new android.widget.Button(activity);
        retry.setText("Dashboard stopped repeatedly. Tap to retry.");
        retry.setOnClickListener(v -> {
            v.setEnabled(false);
            activity.recreate();
        });
        activity.setContentView(retry);
    }

    static void rendererGone(WebView view) {
        // A WebView whose renderer has exited can only be removed and destroyed.
        detach(view);
        view.destroy();
    }

    static void destroy(WebView view) {
        if (view == null) return;
        detach(view);
        view.stopLoading();
        view.onPause();
        view.setWebChromeClient(null);
        view.setWebViewClient(new WebViewClient());
        view.removeAllViews();
        view.destroy();
    }
}
