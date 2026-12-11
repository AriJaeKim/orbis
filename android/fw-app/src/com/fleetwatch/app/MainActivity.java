package com.fleetwatch.app;

import android.app.Activity;
import android.app.AlertDialog;
import android.app.PendingIntent;
import android.Manifest;
import android.content.pm.PackageManager;
import android.content.ActivityNotFoundException;
import android.content.ClipData;
import android.content.Context;
import android.content.Intent;
import android.content.SharedPreferences;
import android.content.pm.PackageInstaller;
import android.graphics.Color;
import android.graphics.Insets;
import android.net.ConnectivityManager;
import android.net.Network;
import android.net.NetworkCapabilities;
import android.net.Uri;
import android.os.Build;
import android.os.Bundle;
import android.provider.MediaStore;
import android.provider.Settings;
import android.speech.RecognizerIntent;
import android.text.InputType;
import android.view.Gravity;
import android.view.Menu;
import android.view.MenuItem;
import android.view.View;
import android.view.WindowInsets;
import android.webkit.CookieManager;
import android.webkit.JsPromptResult;
import android.webkit.PermissionRequest;
import android.webkit.ValueCallback;
import android.webkit.WebChromeClient;
import android.webkit.WebResourceError;
import android.webkit.WebResourceRequest;
import android.webkit.WebResourceResponse;
import android.webkit.WebSettings;
import android.webkit.WebView;
import android.webkit.WebViewClient;
import android.webkit.SslErrorHandler;
import android.net.http.SslError;
import android.widget.EditText;
import android.widget.FrameLayout;
import android.widget.LinearLayout;
import android.widget.TextView;
import android.widget.Toast;

import java.io.ByteArrayInputStream;
import java.io.ByteArrayOutputStream;
import java.io.File;
import java.io.FileInputStream;
import java.io.FileOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.net.HttpURLConnection;
import java.net.URI;
import java.net.URL;
import java.nio.charset.StandardCharsets;

public final class MainActivity extends Activity {
    private static final String PREFS = "fw_app_prefs";
    private static final String KEY_URL = "server_url";
    private static final String APP_VERSION = "0.1.5";
    private static final String CANVAS_BG_COLOR = "#131314";
    private static final String OVERLAY_BG_COLOR = "#F2131314";
    private static final int MAX_REDIRECTS = 2;
    private static final int REQUEST_FILE_CHOOSER = 4001;
    private static final int MENU_ITEM_SETTINGS = 1;
    private static final int SETTINGS_ITEM_SERVER_URL = 0;
    private static final int SETTINGS_ITEM_RELOAD_PAGE = 1;
    private static final int SETTINGS_ITEM_UPDATE_APK = 2;
    private static final int SETTINGS_ITEM_BUBBLES = 3;
    private static final int REQUEST_BUBBLE_PERMISSION = 4002;
    private static final float PILL_TEXT_SIZE_SP = 15f;
    private static final int PILL_PADDING_H_DP = 12;
    private static final int PILL_PADDING_V_DP = 7;
    private static final int PILL_MARGIN_START_DP = 6;
    private volatile boolean updating = false;

    private WebView webView;
    private ValueCallback<Uri[]> pendingFileChooserCallback;
    private PermissionRequest pendingAudioPermissionRequest;
    private boolean voiceRecognitionInFlight;
    private LinearLayout errorOverlay;
    private TextView errorDetail;
    private TextView errorAction;
    private final ConnectionStateDecider connectionState = new ConnectionStateDecider();
    private long currentNavigationId;
    private String currentNavigationUrl = "";

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);

        FrameLayout root = new FrameLayout(this);
        root.setBackgroundColor(Color.parseColor(CANVAS_BG_COLOR));
        root.setFitsSystemWindows(true);
        root.setOnApplyWindowInsetsListener((view, insets) -> {
            if (Build.VERSION.SDK_INT >= 30) {
                Insets bars = insets.getInsets(
                        WindowInsets.Type.systemBars()
                                | WindowInsets.Type.displayCutout()
                                | WindowInsets.Type.ime());
                view.setPadding(bars.left, bars.top, bars.right, bars.bottom);
                return WindowInsets.CONSUMED;
            }
            view.setPadding(
                    insets.getSystemWindowInsetLeft(),
                    insets.getSystemWindowInsetTop(),
                    insets.getSystemWindowInsetRight(),
                    insets.getSystemWindowInsetBottom());
            return insets.consumeSystemWindowInsets();
        });

        webView = new WebView(this);
        webView.setBackgroundColor(Color.parseColor(CANVAS_BG_COLOR));
        configureWebView(webView);
        root.addView(webView, new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT,
                FrameLayout.LayoutParams.MATCH_PARENT));

        errorOverlay = buildErrorOverlay();
        errorOverlay.setVisibility(View.GONE);
        root.addView(errorOverlay, new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT,
                FrameLayout.LayoutParams.MATCH_PARENT));

        setContentView(root);
        loadSavedUrl();
    }

    private void configureWebView(WebView view) {
        WebSettings settings = view.getSettings();
        settings.setJavaScriptEnabled(true);
        settings.setDomStorageEnabled(true);
        settings.setDatabaseEnabled(true);
        settings.setLoadsImagesAutomatically(true);
        settings.setUseWideViewPort(true);
        settings.setLoadWithOverviewMode(true);
        settings.setBuiltInZoomControls(false);
        settings.setDisplayZoomControls(false);
        settings.setAllowFileAccess(false);
        settings.setAllowContentAccess(true);
        settings.setMixedContentMode(WebSettings.MIXED_CONTENT_NEVER_ALLOW);

        CookieManager cookies = CookieManager.getInstance();
        cookies.setAcceptCookie(true);
        cookies.setAcceptThirdPartyCookies(view, false);

        view.setWebChromeClient(new WebChromeClient() {
            @Override
            public boolean onJsPrompt(WebView web, String url, String message, String value, JsPromptResult result) {
                if (message != null && message.startsWith(PhoneSettingsBridge.PREFIX)) {
                    runOnUiThread(() -> {
                        String server = savedUrl(MainActivity.this);
                        boolean transportAllowed = !isCleartextUrl(server) || hasActiveVpnTransport(MainActivity.this);
                        String response = !isFinishing() && !isDestroyed() && web == webView
                                ? phoneSettings.invoke(server, url, web.getUrl(), transportAllowed, message, value)
                                : null;
                        if (response == null) result.cancel();
                        else result.confirm(response);
                    });
                    return true;
                }
                boolean probe = "FleetWatchAndroid.canUseBubbles".equals(message);
                if (!probe && !"FleetWatchAndroid.openPageBubble".equals(message)) {
                    return super.onJsPrompt(web, url, message, value, result);
                }
                String server = savedUrl(MainActivity.this);
                boolean enabled = Build.VERSION.SDK_INT >= Build.VERSION_CODES.R
                        && getSharedPreferences(PREFS, MODE_PRIVATE).getBoolean(PageBubbles.PREF_ENABLED, false)
                        && BubblePage.isDocument(server, url) && BubblePage.isDocument(server, web.getUrl())
                        && (!isCleartextUrl(server) || hasActiveVpnTransport(MainActivity.this));
                result.confirm(Boolean.toString(enabled && PageBubbles.handle(MainActivity.this, probe, value)));
                return true;
            }

            @Override
            public void onPermissionRequest(PermissionRequest request) {
                if (request == null) {
                    return;
                }
                runOnUiThread(() -> handleWebPermissionRequest(request));
            }

            @Override
            public void onPermissionRequestCanceled(PermissionRequest request) {
                if (request == null) {
                    return;
                }
                runOnUiThread(() -> {
                    if (pendingAudioPermissionRequest == request) {
                        pendingAudioPermissionRequest = null;
                    }
                });
            }

            @Override
            public boolean onShowFileChooser(
                    WebView webView,
                    ValueCallback<Uri[]> filePathCallback,
                    FileChooserParams fileChooserParams) {
                if (filePathCallback == null) {
                    return false;
                }
                if (pendingFileChooserCallback != null) {
                    pendingFileChooserCallback.onReceiveValue(null);
                    pendingFileChooserCallback = null;
                }
                pendingFileChooserCallback = filePathCallback;

                if (launchFileChooser(fileChooserParams)) {
                    return true;
                }
                pendingFileChooserCallback.onReceiveValue(null);
                pendingFileChooserCallback = null;
                Toast.makeText(
                    MainActivity.this,
                    "No file picker available on this device",
                    Toast.LENGTH_SHORT
                ).show();
                return false;
            }
        });
        view.setWebViewClient(new WebViewClient() {
            @Override
            public WebResourceResponse shouldInterceptRequest(WebView v, WebResourceRequest request) {
                Uri uri = request != null ? request.getUrl() : null;
                if (uri != null && "http".equalsIgnoreCase(uri.getScheme())
                        && !hasActiveVpnTransport(MainActivity.this)) {
                    return new WebResourceResponse(
                            "text/plain",
                            "utf-8",
                            403,
                            "Forbidden",
                            java.util.Collections.emptyMap(),
                            new ByteArrayInputStream(new byte[0]));
                }
                return super.shouldInterceptRequest(v, request);
            }

            @Override
            public boolean shouldOverrideUrlLoading(WebView v, WebResourceRequest request) {
                Uri uri = request != null ? request.getUrl() : null;
                String saved = savedUrl(MainActivity.this);
                if (uri != null && !saved.isEmpty()
                        && ApkUpdateVerifier.isSameOrigin(saved, uri.toString())) {
                    String path = uri.getPath();
                    if (path != null && (path.startsWith("/download/") || path.endsWith(".apk"))) {
                        triggerApkUpdate();
                        return true;
                    }
                    return false;
                }
                return true;
            }

            @Override
            public void onPageStarted(WebView v, String url, android.graphics.Bitmap favicon) {
                super.onPageStarted(v, url, favicon);
                clearPendingAudioPermissionRequest();
                currentNavigationUrl = url != null ? url : "";
                currentNavigationId = connectionState.onNavigationStarted();
            }

            @Override
            public void onPageFinished(WebView v, String url) {
                super.onPageFinished(v, url);
                String server = savedUrl(MainActivity.this);
                if (PhoneSettingsBridge.isAllowed(server, url, v.getUrl(),
                        !isCleartextUrl(server) || hasActiveVpnTransport(MainActivity.this))) {
                    v.evaluateJavascript(PhoneSettingsBridge.script(
                            org.json.JSONObject.quote(BubblePage.entryUrl(server))), null);
                }
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R && BubblePage.isDocument(server, url)) {
                    BubbleWebView.attach(v, server, null);
                }
                if (url != null && url.equals(currentNavigationUrl)
                        && ApkUpdateVerifier.isSameOrigin(server, url)
                        && connectionState.onPageFinished(currentNavigationId)) {
                    errorOverlay.setVisibility(View.GONE);
                }
            }

            @Override
            public void onReceivedError(WebView v, WebResourceRequest request, WebResourceError error) {
                if (request != null && request.isForMainFrame()) {
                    CharSequence desc = error != null ? error.getDescription() : "Unable to reach server";
                    int code = error != null ? error.getErrorCode() : 0;
                    connectionState.onMainFrameFailure(currentNavigationId);
                    showOfflineError(code, false, String.valueOf(desc));
                }
            }

            @Override
            public void onReceivedSslError(WebView v, SslErrorHandler handler, SslError error) {
                handler.cancel();
                String failingUrl = error != null ? error.getUrl() : null;
                if (failingUrl != null && !ApkUpdateVerifier.isSameOrigin(savedUrl(MainActivity.this), failingUrl)) {
                    return;
                }
                connectionState.onMainFrameFailure(currentNavigationId);
                showOfflineError(ConnectionStateDecider.ERROR_FAILED_SSL_HANDSHAKE, true,
                        error != null ? error.toString() : "TLS certificate error");
            }
        });
    }

    @Override
    public boolean onCreateOptionsMenu(Menu menu) {
        menu.add(Menu.NONE, MENU_ITEM_SETTINGS, Menu.NONE, "Settings");
        return true;
    }

    @Override
    public boolean onOptionsItemSelected(MenuItem item) {
        if (item.getItemId() == MENU_ITEM_SETTINGS) {
            showSettingsDialog();
            return true;
        }
        return super.onOptionsItemSelected(item);
    }

    private void showSettingsDialog() {
        java.util.List<String> items = new java.util.ArrayList<>(java.util.Arrays.asList(
                "Server URL",
                "Reload Page",
                "Update APK"
        ));
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) items.add("Page bubbles");
        new AlertDialog.Builder(this)
                .setTitle("Fleet Watch v" + APP_VERSION + " — Settings")
                .setItems(items.toArray(new String[0]), (dialog, which) -> {
                    if (which == SETTINGS_ITEM_SERVER_URL) {
                        showUrlDialog();
                    } else if (which == SETTINGS_ITEM_RELOAD_PAGE) {
                        reloadPage();
                    } else if (which == SETTINGS_ITEM_UPDATE_APK) {
                        triggerApkUpdate();
                    } else if (which == SETTINGS_ITEM_BUBBLES) {
                        configurePageBubbles();
                    }
                })
                .setNegativeButton(R.string.action_cancel, null)
                .show();
    }

    private final PhoneSettingsBridge phoneSettings = new PhoneSettingsBridge(APP_VERSION,
            this::showSettingsDialog, this::showUrlDialog, this::reloadPage, this::triggerApkUpdate,
            this::getPageBubblesEnabled, this::setPageBubblesEnabled,
            this::isVoiceInputAvailable, this::startVoiceInput);

    private boolean getPageBubblesEnabled() {
        return Build.VERSION.SDK_INT >= Build.VERSION_CODES.R
                && getSharedPreferences(PREFS, MODE_PRIVATE).getBoolean(PageBubbles.PREF_ENABLED, false);
    }

    private void setPageBubblesEnabled(boolean enabled) {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.R) return;
        getSharedPreferences(PREFS, MODE_PRIVATE).edit().putBoolean(PageBubbles.PREF_ENABLED, enabled).apply();
        if (!enabled) return;
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU
                && checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS)
                != PackageManager.PERMISSION_GRANTED) {
            requestPermissions(new String[]{Manifest.permission.POST_NOTIFICATIONS}, REQUEST_BUBBLE_PERMISSION);
        } else {
            openBubbleSettings();
        }
    }

    private void configurePageBubbles() {
        boolean enabled = getPageBubblesEnabled();
        AlertDialog.Builder dialog = new AlertDialog.Builder(this)
                .setTitle("Page bubbles")
                .setMessage("Open mobile navigation tabs over other apps. In Android settings, "
                        + "allow all conversations to bubble to use every Fleet Watch page.")
                .setNegativeButton(R.string.action_cancel, null)
                .setPositiveButton(enabled ? "Android settings" : "Enable",
                        (d, which) -> setPageBubblesEnabled(true));
        if (enabled) dialog.setNeutralButton("Disable", (d, w) -> setPageBubblesEnabled(false));
        dialog.show();
    }

    private void openBubbleSettings() {
        try {
            startActivity(new Intent(Settings.ACTION_APP_NOTIFICATION_BUBBLE_SETTINGS)
                    .putExtra(Settings.EXTRA_APP_PACKAGE, getPackageName()));
        } catch (ActivityNotFoundException unavailable) {
            Toast.makeText(this, "Check Bubbles in Android notification settings", Toast.LENGTH_LONG).show();
        }
    }

    @Override
    public void onRequestPermissionsResult(int code, String[] permissions, int[] results) {
        super.onRequestPermissionsResult(code, permissions, results);
        if (code == MicBridge.REQUEST_AUDIO_PERMISSION) {
            handleAudioPermissionResult(permissions, results);
            return;
        }
        if (code != REQUEST_BUBBLE_PERMISSION || results == null || results.length == 0) return;
        if (results[0] == PackageManager.PERMISSION_GRANTED) {
            openBubbleSettings();
        } else {
            Toast.makeText(this, "Page bubbles need notifications. You can enable them in Android settings.",
                    Toast.LENGTH_LONG).show();
        }
    }

    private void handleWebPermissionRequest(PermissionRequest request) {
        if (isFinishing() || isDestroyed() || webView == null) {
            denyPermissionRequestQuietly(request);
            return;
        }
        String server = savedUrl(this);
        Uri originUri = request.getOrigin();
        String requestOrigin = originUri != null ? originUri.toString() : null;
        boolean transportAllowed = !isCleartextUrl(server) || hasActiveVpnTransport(this);
        boolean hasRecordAudio = checkSelfPermission(Manifest.permission.RECORD_AUDIO)
                == PackageManager.PERMISSION_GRANTED;
        MicBridge.PermissionDecision decision = MicBridge.decidePermission(
                server,
                requestOrigin,
                webView.getUrl(),
                transportAllowed,
                request.getResources(),
                hasRecordAudio);
        if (decision == MicBridge.PermissionDecision.GRANT_AUDIO) {
            grantAudioPermissionQuietly(request);
        } else if (decision == MicBridge.PermissionDecision.REQUEST_RUNTIME_PERMISSION) {
            clearPendingAudioPermissionRequest();
            pendingAudioPermissionRequest = request;
            requestPermissions(
                    new String[]{Manifest.permission.RECORD_AUDIO},
                    MicBridge.REQUEST_AUDIO_PERMISSION);
        } else {
            denyPermissionRequestQuietly(request);
        }
    }

    private void handleAudioPermissionResult(String[] permissions, int[] results) {
        PermissionRequest pending = pendingAudioPermissionRequest;
        pendingAudioPermissionRequest = null;
        if (pending == null) {
            return;
        }
        boolean granted = MicBridge.isRecordAudioGrantResult(
                permissions, results, PackageManager.PERMISSION_GRANTED);
        if (granted && !isFinishing() && !isDestroyed() && webView != null) {
            String server = savedUrl(this);
            Uri originUri = pending.getOrigin();
            String requestOrigin = originUri != null ? originUri.toString() : null;
            boolean transportAllowed = !isCleartextUrl(server) || hasActiveVpnTransport(this);
            if (MicBridge.isTrustedMicOrigin(server, requestOrigin, webView.getUrl(), transportAllowed)) {
                grantAudioPermissionQuietly(pending);
                return;
            }
        }
        denyPermissionRequestQuietly(pending);
    }

    private void clearPendingAudioPermissionRequest() {
        PermissionRequest pending = pendingAudioPermissionRequest;
        pendingAudioPermissionRequest = null;
        if (pending != null) {
            denyPermissionRequestQuietly(pending);
        }
    }

    private static void grantAudioPermissionQuietly(PermissionRequest request) {
        try {
            request.grant(new String[]{PermissionRequest.RESOURCE_AUDIO_CAPTURE});
        } catch (IllegalStateException ignored) {
        }
    }

    private static void denyPermissionRequestQuietly(PermissionRequest request) {
        try {
            request.deny();
        } catch (IllegalStateException ignored) {
        }
    }

    private Intent buildVoiceRecognitionIntent(String languageTag) {
        Intent intent = new Intent(RecognizerIntent.ACTION_RECOGNIZE_SPEECH);
        intent.putExtra(RecognizerIntent.EXTRA_LANGUAGE_MODEL, RecognizerIntent.LANGUAGE_MODEL_FREE_FORM);
        intent.putExtra(RecognizerIntent.EXTRA_MAX_RESULTS, MicBridge.VOICE_MAX_RESULTS);
        intent.putExtra(RecognizerIntent.EXTRA_PROMPT, getString(R.string.voice_input_prompt));
        if (languageTag != null) {
            intent.putExtra(RecognizerIntent.EXTRA_LANGUAGE, languageTag);
        }
        return intent;
    }

    private boolean isVoiceInputAvailable() {
        Intent intent = new Intent(RecognizerIntent.ACTION_RECOGNIZE_SPEECH);
        return intent.resolveActivity(getPackageManager()) != null;
    }

    private boolean startVoiceInput(String languageTag) {
        if (isFinishing() || isDestroyed() || webView == null || voiceRecognitionInFlight) {
            return false;
        }
        if (!isVoiceInputAvailable()) {
            dispatchVoiceResultToWeb(MicBridge.formatErrorPayload(MicBridge.ERROR_UNAVAILABLE));
            return false;
        }
        Intent intent = buildVoiceRecognitionIntent(languageTag);
        try {
            voiceRecognitionInFlight = true;
            startActivityForResult(intent, MicBridge.REQUEST_VOICE_RECOGNITION);
            return true;
        } catch (ActivityNotFoundException | SecurityException failed) {
            voiceRecognitionInFlight = false;
            dispatchVoiceResultToWeb(MicBridge.formatErrorPayload(MicBridge.ERROR_LAUNCH_FAILED));
            return false;
        }
    }

    private void dispatchVoiceResultToWeb(String jsonPayload) {
        if (isFinishing() || isDestroyed() || webView == null) {
            return;
        }
        String server = savedUrl(this);
        boolean transportAllowed = !isCleartextUrl(server) || hasActiveVpnTransport(this);
        String currentUrl = webView.getUrl();
        if (!PhoneSettingsBridge.isAllowed(server, currentUrl, currentUrl, transportAllowed)) {
            return;
        }
        String script = MicBridge.buildDispatchScript(server, jsonPayload);
        if (script != null) {
            webView.evaluateJavascript(script, null);
        }
    }

    private void reloadPage() {
        String saved = savedUrl(this);
        if (isCleartextUrl(saved) && !hasActiveVpnTransport(this)) {
            if (webView != null) {
                webView.stopLoading();
            }
            showOfflineError(
                    ConnectionStateDecider.ERROR_CONNECT,
                    false,
                    "Connect Tailscale VPN before using a direct 100.x Tailscale IP");
            return;
        }
        String current = webView != null ? webView.getUrl() : null;
        if (!saved.isEmpty() && current != null && ApkUpdateVerifier.isSameOrigin(saved, current)) {
            webView.reload();
        } else {
            loadSavedUrl();
        }
    }

    private void triggerApkUpdate() {
        String base = savedUrl(this);
        if (!isValidUrl(base)) {
            Toast.makeText(
                    this,
                    "Set a valid https:// or Tailscale IP Fleet Watch URL first",
                    Toast.LENGTH_LONG).show();
            showUrlDialog();
            return;
        }
        if (!getPackageManager().canRequestPackageInstalls()) {
            Toast.makeText(
                    this,
                    "Allow Fleet Watch to install updates once, then open Settings > Update APK again",
                    Toast.LENGTH_LONG).show();
            Intent intent = new Intent(
                    Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES,
                    Uri.parse("package:" + getPackageName()));
            startActivity(intent);
            return;
        }
        if (updating) {
            Toast.makeText(this, "Update already in progress...", Toast.LENGTH_SHORT).show();
            return;
        }
        updating = true;
        Toast.makeText(this, "Updating Fleet Watch...", Toast.LENGTH_SHORT).show();
        while (base.endsWith("/")) {
            base = base.substring(0, base.length() - 1);
        }
        final String trustedBase = base;
        new Thread(() -> downloadAndInstallApk(trustedBase), "fw-apk-updater").start();
    }

    private static final class ValidatedConnection {
        final HttpURLConnection conn;
        final String finalUrl;

        ValidatedConnection(HttpURLConnection conn, String finalUrl) {
            this.conn = conn;
            this.finalUrl = finalUrl;
        }
    }

    private ValidatedConnection openValidatedConnection(String trustedOriginUrl, String initialUrl)
            throws IOException {
        String currentUrl = initialUrl;
        for (int redirects = 0; ; redirects++) {
            if (!ApkUpdateVerifier.isSameOrigin(trustedOriginUrl, currentUrl)) {
                throw new SecurityException("Rejected non-HTTPS or cross-origin update URL");
            }
            HttpURLConnection conn = (HttpURLConnection) new URL(currentUrl).openConnection();
            conn.setInstanceFollowRedirects(false);
            conn.setConnectTimeout(10_000);
            conn.setReadTimeout(20_000);
            conn.setRequestMethod("GET");
            int code = conn.getResponseCode();
            if (code == HttpURLConnection.HTTP_OK) {
                return new ValidatedConnection(conn, currentUrl);
            }
            if (code >= 300 && code < 400) {
                String location = conn.getHeaderField("Location");
                conn.disconnect();
                if (redirects >= MAX_REDIRECTS) {
                    throw new SecurityException("Too many HTTP redirects");
                }
                URI next = ApkUpdateVerifier.validateRedirect(trustedOriginUrl, currentUrl, code, location);
                currentUrl = next.toString();
                continue;
            }
            conn.disconnect();
            throw new IllegalStateException("HTTP " + code);
        }
    }

    private String readBoundedText(InputStream in, long maxBytes) throws IOException {
        ByteArrayOutputStream out = new ByteArrayOutputStream();
        byte[] buf = new byte[4096];
        long total = 0L;
        int n;
        while ((n = in.read(buf)) != -1) {
            if (n == 0) {
                continue;
            }
            total += n;
            if (total > maxBytes) {
                throw new SecurityException("Manifest exceeds maximum allowed size");
            }
            out.write(buf, 0, n);
        }
        return new String(out.toByteArray(), StandardCharsets.UTF_8);
    }

    private void downloadAndInstallApk(String trustedBaseUrl) {
        File stagedApk = null;
        PackageInstaller.Session session = null;
        try {
            if (!ApkUpdateVerifier.isValidServerUrl(trustedBaseUrl)) {
                throw new SecurityException("Invalid Fleet Watch server URL");
            }
            if (isCleartextUrl(trustedBaseUrl) && !hasActiveVpnTransport(this)) {
                throw new SecurityException("Tailscale VPN must be active for direct IP updates");
            }
            String manifestUrl = trustedBaseUrl + "/download/fleet-watch.json";
            String manifestJson;
            String finalManifestUrl;
            ValidatedConnection manifestConn = openValidatedConnection(trustedBaseUrl, manifestUrl);
            try (InputStream in = manifestConn.conn.getInputStream()) {
                finalManifestUrl = manifestConn.finalUrl;
                manifestJson = readBoundedText(in, ApkUpdateVerifier.MAX_MANIFEST_BYTES);
            } finally {
                manifestConn.conn.disconnect();
            }
            ApkUpdateVerifier.Manifest manifest = ApkUpdateVerifier.parseManifest(manifestJson);

            String targetApk = manifest.apkPathOrUrl != null
                    ? manifest.apkPathOrUrl
                    : "/download/fleet-watch.apk";
            URI apkUri = ApkUpdateVerifier.resolveAndValidateUrl(
                    trustedBaseUrl, finalManifestUrl, targetApk);

            stagedApk = File.createTempFile("fw-update-", ".apk", getCacheDir());
            ValidatedConnection apkConn = openValidatedConnection(trustedBaseUrl, apkUri.toString());
            try (InputStream in = apkConn.conn.getInputStream();
                 OutputStream stagedOut = new FileOutputStream(stagedApk)) {
                ApkUpdateVerifier.copyAndVerifySha256(
                        in,
                        stagedOut,
                        manifest.sha256,
                        manifest.bytes,
                        ApkUpdateVerifier.MAX_APK_BYTES);
            } finally {
                apkConn.conn.disconnect();
            }

            long stagedLength = stagedApk.length();
            PackageInstaller installer = getPackageManager().getPackageInstaller();
            PackageInstaller.SessionParams params =
                    new PackageInstaller.SessionParams(PackageInstaller.SessionParams.MODE_FULL_INSTALL);
            params.setAppPackageName(getPackageName());
            if (Build.VERSION.SDK_INT >= 31) {
                params.setRequireUserAction(PackageInstaller.SessionParams.USER_ACTION_NOT_REQUIRED);
            }
            int sessionId = installer.createSession(params);
            session = installer.openSession(sessionId);
            try (InputStream verifiedIn = new FileInputStream(stagedApk);
                 OutputStream out = session.openWrite("fleet-watch-update.apk", 0, stagedLength)) {
                byte[] buf = new byte[16384];
                int n;
                while ((n = verifiedIn.read(buf)) > 0) {
                    out.write(buf, 0, n);
                }
                session.fsync(out);
            }
            Intent callback = new Intent(this, InstallResultReceiver.class);
            int flags = PendingIntent.FLAG_UPDATE_CURRENT;
            if (Build.VERSION.SDK_INT >= 31) {
                flags |= PendingIntent.FLAG_MUTABLE;
            }
            PendingIntent pi = PendingIntent.getBroadcast(this, sessionId, callback, flags);
            session.commit(pi.getIntentSender());
            session.close();
            session = null;
        } catch (Exception e) {
            if (session != null) {
                try {
                    session.abandon();
                } catch (Exception ignored) {
                }
            }
            final String err = e.getMessage() != null ? e.getMessage() : e.getClass().getSimpleName();
            runOnUiThread(() -> Toast.makeText(
                    MainActivity.this,
                    "Update failed: " + err,
                    Toast.LENGTH_LONG).show());
        } finally {
            if (stagedApk != null) {
                // Best-effort cleanup of staged APK after PackageInstaller copy or failure.
                //noinspection ResultOfMethodCallIgnored
                stagedApk.delete();
            }
            updating = false;
        }
    }

    private TextView makePill(String label, View.OnClickListener listener) {
        TextView btn = new TextView(this);
        btn.setText(label);
        btn.setTextColor(Color.parseColor("#E0F2FE"));
        btn.setTextSize(PILL_TEXT_SIZE_SP);
        btn.setGravity(Gravity.CENTER);
        btn.setBackgroundColor(Color.parseColor("#CC0F172A"));
        int padH = dp(PILL_PADDING_H_DP);
        int padV = dp(PILL_PADDING_V_DP);
        btn.setPadding(padH, padV, padH, padV);
        LinearLayout.LayoutParams lp = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.WRAP_CONTENT,
                LinearLayout.LayoutParams.WRAP_CONTENT);
        lp.setMargins(dp(PILL_MARGIN_START_DP), 0, 0, 0);
        btn.setLayoutParams(lp);
        btn.setOnClickListener(listener);
        return btn;
    }

    private LinearLayout buildErrorOverlay() {
        LinearLayout box = new LinearLayout(this);
        box.setOrientation(LinearLayout.VERTICAL);
        box.setGravity(Gravity.CENTER);
        box.setBackgroundColor(Color.parseColor(OVERLAY_BG_COLOR));
        int pad = dp(28);
        box.setPadding(pad, pad, pad, pad);

        TextView title = new TextView(this);
        title.setText("Fleet Watch Offline");
        title.setTextColor(Color.parseColor("#F8FAFC"));
        title.setTextSize(22f);
        title.setGravity(Gravity.CENTER);
        box.addView(title);

        errorDetail = new TextView(this);
        errorDetail.setText("");
        errorDetail.setTextColor(Color.parseColor("#94A3B8"));
        errorDetail.setTextSize(14f);
        errorDetail.setGravity(Gravity.CENTER);
        errorDetail.setPadding(0, dp(12), 0, dp(20));
        box.addView(errorDetail);

        LinearLayout actions = new LinearLayout(this);
        actions.setOrientation(LinearLayout.HORIZONTAL);
        actions.setGravity(Gravity.CENTER);
        errorAction = makePill("Retry", v -> loadSavedUrl());
        actions.addView(errorAction);
        actions.addView(makePill("Settings", v -> showSettingsDialog()));
        box.addView(actions);
        return box;
    }

    private void showOfflineError(int webErrorCode, boolean tlsFailure, String detail) {
        String url = savedUrl(this);
        ConnectionStateDecider.Decision decision = ConnectionStateDecider.decide(
                !url.isEmpty(), webErrorCode, tlsFailure, url);
        switch (decision.action) {
            case SET_SERVER_URL:
                errorDetail.setText("Set your Fleet Watch server URL to connect.");
                errorAction.setText("Set server URL");
                errorAction.setOnClickListener(v -> showUrlDialog());
                break;
            case CHECK_SERVER_CERTIFICATE:
                errorDetail.setText("Check the configured Fleet Watch server certificate, then retry.");
                errorAction.setText("Check server certificate");
                errorAction.setOnClickListener(v -> showUrlDialog());
                break;
            case RETRY_CONNECTION:
            default:
                String guidance = decision.showTailscaleGuidance
                        ? "Turn on Tailscale on your phone, then retry.\n"
                        : "Retry the connection to your Fleet Watch server.\n";
                errorDetail.setText(guidance + url);
                errorAction.setText("Retry");
                errorAction.setOnClickListener(v -> loadSavedUrl());
                break;
        }
        errorDetail.append("\n(" + detail + ")");
        errorOverlay.setVisibility(View.VISIBLE);
    }

    static boolean isCleartextUrl(String url) {
        if (url == null) {
            return false;
        }
        String scheme = Uri.parse(url.trim()).getScheme();
        return "http".equalsIgnoreCase(scheme);
    }

    static boolean hasActiveVpnTransport(Context context) {
        try {
            ConnectivityManager cm = (ConnectivityManager) context.getSystemService(Context.CONNECTIVITY_SERVICE);
            if (cm == null) {
                return false;
            }
            Network active = cm.getActiveNetwork();
            if (active == null) {
                return false;
            }
            NetworkCapabilities caps = cm.getNetworkCapabilities(active);
            return caps != null && caps.hasTransport(NetworkCapabilities.TRANSPORT_VPN);
        } catch (RuntimeException ignored) {
            return false;
        }
    }

    private void loadSavedUrl() {
        String saved = savedUrl(this);
        if (saved.isEmpty()) {
            showOfflineError(0, false, "Server URL not configured");
            showUrlDialog();
            return;
        }
        if (isCleartextUrl(saved) && !hasActiveVpnTransport(this)) {
            showOfflineError(
                    ConnectionStateDecider.ERROR_CONNECT,
                    false,
                    "Connect Tailscale VPN before using a direct 100.x Tailscale IP");
            return;
        }
        webView.loadUrl(saved);
    }

    static String savedUrl(Context context) {
        SharedPreferences prefs = context.getSharedPreferences(PREFS, Context.MODE_PRIVATE);
        String saved = prefs.getString(KEY_URL, "");
        if (isValidUrl(saved)) {
            return saved.trim();
        }
        if (isValidUrl(BuildConfig.DEFAULT_URL)) {
            return BuildConfig.DEFAULT_URL.trim();
        }
        String fallback = context.getString(R.string.default_url);
        return isValidUrl(fallback) ? fallback.trim() : "";
    }

    static boolean isValidUrl(String raw) {
        return ApkUpdateVerifier.isValidServerUrl(raw);
    }

    private void showUrlDialog() {
        EditText input = new EditText(this);
        input.setInputType(InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_VARIATION_URI);
        input.setHint(R.string.settings_hint);
        input.setText(savedUrl(this));

        new AlertDialog.Builder(this)
                .setTitle("Fleet Watch v" + APP_VERSION + " — Server URL")
                .setView(input)
                .setPositiveButton(R.string.action_save, (d, which) -> {
                    String candidate = input.getText().toString().trim();
                    if (!isValidUrl(candidate)) {
                        Toast.makeText(
                                this,
                                "Enter a valid https:// or Tailscale IP Fleet Watch URL",
                                Toast.LENGTH_LONG).show();
                        return;
                    }
                    getSharedPreferences(PREFS, Context.MODE_PRIVATE)
                            .edit()
                            .putString(KEY_URL, candidate)
                            .apply();
                    loadSavedUrl();
                })
                .setNegativeButton(R.string.action_cancel, null)
                .show();
    }

    @Override
    protected void onActivityResult(int requestCode, int resultCode, Intent data) {
        if (requestCode == REQUEST_FILE_CHOOSER) {
            ValueCallback<Uri[]> callback = pendingFileChooserCallback;
            pendingFileChooserCallback = null;
            if (callback != null) {
                callback.onReceiveValue(extractChooserUris(resultCode, data));
            }
            return;
        }
        if (requestCode == MicBridge.REQUEST_VOICE_RECOGNITION) {
            voiceRecognitionInFlight = false;
            java.util.ArrayList<String> matches = data != null
                    ? data.getStringArrayListExtra(RecognizerIntent.EXTRA_RESULTS)
                    : null;
            dispatchVoiceResultToWeb(MicBridge.formatActivityResultPayload(resultCode, matches));
            return;
        }
        super.onActivityResult(requestCode, resultCode, data);
    }

    @Override
    protected void onDestroy() {
        clearPendingAudioPermissionRequest();
        voiceRecognitionInFlight = false;
        if (pendingFileChooserCallback != null) {
            pendingFileChooserCallback.onReceiveValue(null);
            pendingFileChooserCallback = null;
        }
        super.onDestroy();
    }

    private static final String ACTION_PICK_IMAGES = "android.provider.action.PICK_IMAGES";
    private static final String EXTRA_PICK_IMAGES_MAX = "android.provider.extra.PICK_IMAGES_MAX";
    private static final int PHOTO_PICKER_MAX_ITEMS = 10;

    private static boolean isImageOnlyChooser(WebChromeClient.FileChooserParams params) {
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

    private boolean launchFileChooser(WebChromeClient.FileChooserParams params) {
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
                startActivityForResult(photoPicker, REQUEST_FILE_CHOOSER);
                return true;
            } catch (ActivityNotFoundException ignored) {
                // Fall back to system gallery picker on older Android builds without Photo Picker.
            }

            Intent galleryPicker = new Intent(
                Intent.ACTION_PICK,
                MediaStore.Images.Media.EXTERNAL_CONTENT_URI
            );
            galleryPicker.setType("image/*");
            if (allowMultiple) {
                galleryPicker.putExtra(Intent.EXTRA_ALLOW_MULTIPLE, true);
            }
            try {
                startActivityForResult(galleryPicker, REQUEST_FILE_CHOOSER);
                return true;
            } catch (ActivityNotFoundException ignored) {
                // Fall back to ACTION_OPEN_DOCUMENT below.
            }
        }

        Intent docIntent = buildFileChooserIntent(params);
        try {
            startActivityForResult(docIntent, REQUEST_FILE_CHOOSER);
            return true;
        } catch (ActivityNotFoundException ignored) {
            return false;
        }
    }

    private static Intent buildFileChooserIntent(WebChromeClient.FileChooserParams params) {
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

    private static Uri[] extractChooserUris(int resultCode, Intent data) {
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

    @Override
    public void onBackPressed() {
        if (webView != null && webView.canGoBack()) {
            webView.goBack();
        } else {
            super.onBackPressed();
        }
    }

    private int dp(int value) {
        float density = getResources().getDisplayMetrics().density;
        return Math.round(value * density);
    }
}
