package com.fleetwatch.app;

import android.app.Activity;
import android.content.Context;
import android.content.res.AssetManager;
import android.webkit.CookieManager;
import android.webkit.WebResourceRequest;
import android.webkit.WebResourceResponse;

import com.fleetwatch.app.nativeui.NativeTransport;

import java.net.HttpURLConnection;

/** Connects {@link WebShell} to the APK assets, the WebView cookies and WebView requests. */
final class WebShellClient {
    private static final String ASSET_ROOT = "web-shell/";

    private final WebShell shell;

    WebShellClient(Activity owner) {
        Context app = owner.getApplicationContext();
        AssetManager assets = app.getAssets();
        shell = new WebShell(name -> assets.open(ASSET_ROOT + name), new WebShell.Cookies() {
            @Override
            public String get(String url) {
                return CookieManager.getInstance().getCookie(url);
            }

            @Override
            public void set(String url, String cookie) {
                CookieManager.getInstance().setCookie(url, cookie);
            }
        }, (method, url, headers) -> WebShell.http(target -> NativeTransport.openUrl(app, target),
                method, url, headers), WebShell.SYNC_TIMEOUT_MS);
        WebViewLifecycle.bind(owner, shell);
    }

    /** Null means WebView must use the network. */
    WebResourceResponse intercept(String server, WebResourceRequest request) {
        if (request == null || request.getUrl() == null) return null;
        WebShell.Served served = shell.intercept(server, new WebShell.Request(request.getMethod(),
                request.getUrl().toString(), request.isForMainFrame(), request.getRequestHeaders()));
        return served == null ? null : new WebResourceResponse(served.mimeType, served.charset,
                HttpURLConnection.HTTP_OK, "OK", served.headers, served.body);
    }
}
