package com.fleetwatch.app;

import android.app.Activity;
import android.app.Application;
import android.os.Build;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.view.WindowManager;
import android.webkit.CookieManager;
import android.webkit.RenderProcessGoneDetail;
import android.webkit.WebChromeClient;
import android.webkit.WebResourceRequest;
import android.webkit.WebResourceResponse;
import android.webkit.WebSettings;
import android.webkit.WebView;
import android.webkit.WebViewClient;
import android.widget.Button;

import com.fleetwatch.app.nativeui.NativeTransport;

import java.io.ByteArrayInputStream;
import java.io.IOException;
import java.net.URI;
import java.util.Collections;
import java.util.HashMap;
import java.util.Map;

/** Internal, on-demand dashboard. Register non-exported with android:process=":webview".
 * The optional HELLO fields come from the native caller. Never take a URL or cookie from an intent. */
public final class WebDashboardActivity extends Activity {
    public static final String EXTRA_BUNDLE_HASH = "bundle_hash";
    public static final String EXTRA_API_VERSION = "api_version";
    private static boolean directoryConfigured;
    private static final Handler MAIN = new Handler(Looper.getMainLooper());
    static final WebViewLifecyclePool POOL = new WebViewLifecyclePool(new WebViewLifecyclePool.Scheduler() {
        @Override public void postDelayed(Runnable task, long delayMs) { MAIN.postDelayed(task, delayMs); }
        @Override public void cancel(Runnable task) { MAIN.removeCallbacks(task); }
    });

    private String server;
    private String entry;
    private String bundleHash;
    private int apiVersion;
    private volatile Dashboard host;

    @Override protected void onCreate(Bundle state) {
        super.onCreate(state);
        getWindow().addFlags(WindowManager.LayoutParams.FLAG_SECURE);
        server = MainActivity.savedUrl(this);
        entry = BubblePage.entryUrl(server);
        bundleHash = getIntent().getStringExtra(EXTRA_BUNDLE_HASH);
        apiVersion = getIntent().getIntExtra(EXTRA_API_VERSION, 1);
        if (!current() || apiVersion != 1 || getIntent().getData() != null) {
            finish();
            return;
        }
        if (Build.VERSION.SDK_INT >= 28) {
            if (!Application.getProcessName().equals(getPackageName() + ":webview")) {
                finish();
                return;
            }
            if (!directoryConfigured) {
                WebView.setDataDirectorySuffix("webview");
                directoryConfigured = true;
            }
        }
    }

    private boolean current() {
        return entry != null && server.equals(MainActivity.savedUrl(this))
                && (!MainActivity.isCleartextUrl(server) || MainActivity.hasActiveVpnTransport(this));
    }

    @Override protected void onStart() {
        super.onStart();
        if (isFinishing() || !current()) {
            finish();
            return;
        }
        if (host == null) {
            host = new Dashboard();
            setContentView(host.web);
            POOL.onHostVisible(host);
            host.web.loadUrl(entry);
        } else {
            POOL.onHostVisible(host);
        }
    }

    @Override protected void onStop() {
        if (host != null) POOL.onHostHidden(host);
        super.onStop();
    }

    @Override protected void onDestroy() {
        if (host != null) POOL.release(host);
        super.onDestroy();
    }

    private final class Dashboard extends WebViewClient implements WebViewLifecyclePool.Host {
        final WebView web = new WebView(WebDashboardActivity.this);
        private final WebShellDiskCache cache;
        private final String agent;
        private volatile WebShellDiskCache.Page page;

        Dashboard() {
            WebSettings settings = web.getSettings();
            settings.setAllowFileAccess(false);
            settings.setAllowContentAccess(false);
            settings.setMixedContentMode(WebSettings.MIXED_CONTENT_NEVER_ALLOW);
            settings.setDomStorageEnabled(true);
            settings.setJavaScriptEnabled(true);
            settings.setUseWideViewPort(true);
            settings.setLoadWithOverviewMode(true);
            agent = settings.getUserAgentString() + " OrbisNativeFailover";
            settings.setUserAgentString(agent);
            CookieManager.getInstance().setAcceptThirdPartyCookies(web, false);
            cache = new WebShellDiskCache(getCacheDir(), server,
                    name -> getAssets().open("web-shell/" + name), this::fetch);
            web.setWebChromeClient(new WebChromeClient());
            web.setWebViewClient(this);
        }

        private boolean active() {
            return host == this && current();
        }

        private WebShell.Reply fetch(String method, String url, Map<String, String> headers) throws IOException {
            if (!active() || !ApkUpdateVerifier.isSameOrigin(server, url)) throw new IOException("Host changed");
            Map<String, String> request = new HashMap<>(headers);
            request.put("User-Agent", agent);
            String path = URI.create(url).getRawPath();
            boolean document = "/".equals(path);
            if (document) {
                String cookie = CookieManager.getInstance().getCookie(entry);
                if (cookie != null) request.put("Cookie", cookie);
            }
            int limit = WebShell.MANIFEST_PATH.equals(path)
                    ? WebShell.MAX_MANIFEST_BYTES : WebShellDiskCache.MAX_FILE_BYTES;
            WebShell.Reply reply = WebShell.http(target -> NativeTransport.openUrl(WebDashboardActivity.this, target),
                    method, url, request, limit);
            if (!active()) throw new IOException("Dashboard closed");
            if (document && reply.status == 200) {
                for (String cookie : reply.all("Set-Cookie")) CookieManager.getInstance().setCookie(entry, cookie);
            }
            return reply;
        }

        @Override public boolean shouldOverrideUrlLoading(WebView view, WebResourceRequest request) {
            String url = WebViewRecovery.requestUrl(request, WebResourceRequest::getUrl);
            return view != web || !active() || !BubblePage.isDocument(server, url);
        }

        @Override public void onPageStarted(WebView view, String url, android.graphics.Bitmap icon) {
            if (view == web && host == this && (!active() || !BubblePage.isDocument(server, url))) {
                view.stopLoading();
                finish();
            }
        }

        @Override public WebResourceResponse shouldInterceptRequest(WebView view, WebResourceRequest request) {
            String url = WebViewRecovery.requestUrl(request, WebResourceRequest::getUrl);
            if (view != web || !active() || url == null) return denied();
            boolean main = request.isForMainFrame();
            if (main ? !BubblePage.isDocument(server, url) : !ApkUpdateVerifier.isSameOrigin(server, url)) {
                return denied();
            }
            if (!main && !WebShellDiskCache.isStatic(url)) return null; // Live same-origin API.
            if (!"GET".equals(request.getMethod())) return denied();
            try {
                if (main && page == null) page = cache.open(bundleHash, apiVersion);
                WebShellDiskCache.Page snapshot = page;
                if (snapshot == null || !active()) return denied();
                WebShell.Served file = snapshot.serve(new WebShell.Request(request.getMethod(), url,
                        main, request.getRequestHeaders()));
                return new WebResourceResponse(file.mimeType, file.charset, 200, "OK", file.headers, file.body);
            } catch (IOException | RuntimeException unavailable) {
                if (main) MAIN.post(this::offerRetry);
                return denied(); // Never splice a network asset into an already selected generation.
            }
        }

        private void offerRetry() {
            if (host != this || isFinishing() || isDestroyed()) return;
            POOL.release(this);
            Button retry = new Button(WebDashboardActivity.this);
            retry.setText("Dashboard unavailable. Tap to retry.");
            retry.setOnClickListener(button -> recreate());
            setContentView(retry);
        }

        @Override public boolean onRenderProcessGone(WebView view, RenderProcessGoneDetail detail) {
            return WebViewRecovery.rendererGone(host == this ? web : null, view, () -> {
                POOL.onRendererGone(this);
                host = null;
                page = null;
                WebViewLifecycle.rendererGone(web);
            }, () -> WebViewLifecycle.recover(WebDashboardActivity.this));
        }

        @Override public void resume() { web.onResume(); }
        @Override public void resumeTimers() { web.resumeTimers(); }
        @Override public void recoverCursor() {
            // delegate_events.js wakes its cursor-aware reconnect path on pageshow.
            web.evaluateJavascript("window.dispatchEvent(new PageTransitionEvent('pageshow',{persisted:true}))", null);
        }
        @Override public void pause() { web.onPause(); }
        @Override public void pauseTimers() { web.pauseTimers(); }
        @Override public void destroy() {
            if (host == this) host = null;
            page = null;
            WebViewLifecycle.destroy(web);
        }
    }

    private static WebResourceResponse denied() {
        return new WebResourceResponse("text/plain", "utf-8", 403, "Forbidden", Collections.emptyMap(),
                new ByteArrayInputStream(new byte[0]));
    }
}
