package com.fleetwatch.app;

import android.app.Activity;
import android.content.SharedPreferences;
import android.os.Bundle;
import android.webkit.CookieManager;
import android.webkit.RenderProcessGoneDetail;
import android.webkit.WebResourceRequest;
import android.webkit.WebResourceResponse;
import android.webkit.WebSettings;
import android.webkit.WebView;
import android.webkit.WebViewClient;
import java.io.ByteArrayInputStream;
import java.util.Collections;

public final class PageBubbleActivity extends Activity implements SharedPreferences.OnSharedPreferenceChangeListener {
    // shouldInterceptRequest also checks ownership from a WebView worker thread.
    private volatile WebView view;
    private SharedPreferences prefs;
    private String server;
    private String threadId;

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        BubblePage page = BubblePage.find(getIntent().getStringExtra(PageBubbles.EXTRA_PAGE));
        threadId = getIntent().getStringExtra(MessageBubbles.EXTRA_THREAD_ID);
        server = MainActivity.savedUrl(this);
        prefs = getSharedPreferences("fw_app_prefs", MODE_PRIVATE);
        String entry = BubblePage.entryUrl(server);
        if (page == null || entry == null || !transportAllowed(entry)
                || android.os.Build.VERSION.SDK_INT < android.os.Build.VERSION_CODES.R
                || !BubbleMessage.validTarget(page, entry, threadId, getIntent().getIdentifier())
                || !isCurrent()) {
            finish();
            return;
        }
        prefs.registerOnSharedPreferenceChangeListener(this);
        setTitle(page.title);
        view = new WebView(this);
        WebSettings settings = view.getSettings();
        settings.setAllowFileAccess(false);
        settings.setAllowContentAccess(false);
        settings.setMixedContentMode(WebSettings.MIXED_CONTENT_NEVER_ALLOW);
        settings.setJavaScriptEnabled(true);
        settings.setDomStorageEnabled(true);
        settings.setDatabaseEnabled(true);
        settings.setUseWideViewPort(true);
        settings.setLoadWithOverviewMode(true);
        CookieManager.getInstance().setAcceptCookie(true);
        CookieManager.getInstance().setAcceptThirdPartyCookies(view, false);
        view.setWebViewClient(new WebViewClient() {
            @Override
            public boolean onRenderProcessGone(WebView web, RenderProcessGoneDetail detail) {
                return WebViewRecovery.rendererGone(view, web, () -> {
                    view = null;
                    WebViewLifecycle.rendererGone(web);
                }, PageBubbleActivity.this::finish);
            }

            @Override
            public boolean shouldOverrideUrlLoading(WebView web, WebResourceRequest request) {
                String url = WebViewRecovery.requestUrl(request, WebResourceRequest::getUrl);
                if (url == null) return true;
                return web != view || !isCurrent() || !BubblePage.isDocument(server, url) || !transportAllowed(url);
            }

            @Override
            public WebResourceResponse shouldInterceptRequest(WebView web, WebResourceRequest request) {
                String url = WebViewRecovery.requestUrl(request, WebResourceRequest::getUrl);
                boolean allowed = url != null && (request.isForMainFrame()
                        ? BubblePage.isDocument(server, url)
                        : (ApkUpdateVerifier.isSameOrigin(server, url)
                                || BubblePage.isAllowedSubresource(server, url)));
                if (web == view && allowed && isCurrent() && transportAllowed(url)) return null;
                return new WebResourceResponse("text/plain", "utf-8", 403, "Forbidden", Collections.emptyMap(),
                        new ByteArrayInputStream(new byte[0]));
            }

            @Override
            public void onReceivedError(WebView web, WebResourceRequest request,
                    android.webkit.WebResourceError error) {
                if (request == null || request.isForMainFrame()) pageFailed(web);
            }

            @Override
            public void onReceivedHttpError(WebView web, WebResourceRequest request, WebResourceResponse response) {
                if (request == null || request.isForMainFrame()) pageFailed(web);
            }

            @Override
            public void onReceivedSslError(WebView web, android.webkit.SslErrorHandler handler,
                    android.net.http.SslError error) {
                handler.cancel();
                String url = error == null ? null : error.getUrl();
                if (web != null && web == view && url != null && url.equals(web.getUrl())) pageFailed(web);
            }

            @Override
            public void onPageStarted(WebView web, String url, android.graphics.Bitmap icon) {
                if (web != view) return;
                if (!isCurrent() || !BubblePage.isDocument(server, url) || !transportAllowed(url)) {
                    web.stopLoading();
                    finish();
                }
            }

            @Override
            public void onPageFinished(WebView web, String url) {
                if (web == view && !isFinishing() && isCurrent()
                        && BubblePage.isDocument(server, url) && transportAllowed(url)) {
                    BubbleWebView.attach(web, server, page, threadId);
                }
            }
        });
        setContentView(view);
        view.loadUrl(entry);
    }

    private void pageFailed(WebView web) {
        if (web != view || isFinishing() || isDestroyed()) return;
        android.widget.Toast.makeText(this, "Could not load bubble page", android.widget.Toast.LENGTH_SHORT).show();
        finish();
    }

    private boolean isCurrent() {
        return BubblePage.isCurrent(server, MainActivity.savedUrl(this), threadId,
                prefs.getBoolean(PageBubbles.PREF_ENABLED, false), MainActivity.messageBubblesEnabled(this));
    }

    @Override
    public void onSharedPreferenceChanged(SharedPreferences preferences, String key) {
        if (!isCurrent()) finish();
    }

    private boolean transportAllowed(String url) {
        return !MainActivity.isCleartextUrl(url) || MainActivity.hasActiveVpnTransport(this);
    }

    @Override
    protected void onStart() {
        super.onStart();
        if (view != null && (!isCurrent() || !transportAllowed(server))) {
            finish();
            return;
        }
        if (view != null) view.onResume();
    }

    @Override
    protected void onStop() {
        if (view != null) view.onPause();
        super.onStop();
    }

    @Override
    protected void onDestroy() {
        prefs.unregisterOnSharedPreferenceChangeListener(this);
        WebViewLifecycle.destroy(view);
        view = null;
        super.onDestroy();
    }
}
