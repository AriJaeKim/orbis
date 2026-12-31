package com.fleetwatch.app;

import android.app.Activity;
import android.app.AlertDialog;
import android.app.PictureInPictureParams;
import android.Manifest;
import android.content.pm.PackageManager;
import android.content.ActivityNotFoundException;
import android.content.Context;
import android.content.Intent;
import android.content.SharedPreferences;
import android.content.res.Configuration;
import android.graphics.Color;
import android.graphics.drawable.GradientDrawable;
import android.os.Handler;
import android.os.Looper;
import android.os.SystemClock;
import android.util.Rational;
import android.view.HapticFeedbackConstants;
import android.widget.ScrollView;
import android.net.ConnectivityManager;
import android.net.LinkProperties;
import android.net.Network;
import android.net.NetworkCapabilities;
import android.net.NetworkRequest;
import android.net.Uri;
import android.os.Build;
import android.os.Bundle;
import android.provider.Settings;
import android.speech.RecognizerIntent;
import android.text.TextUtils;
import android.view.Gravity;
import android.view.Menu;
import android.view.MenuItem;
import android.view.View;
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
import android.widget.FrameLayout;
import android.widget.LinearLayout;
import android.widget.TextView;
import android.widget.Toast;

import com.fleetwatch.app.ConnectionStateDecider.Transport;
import com.fleetwatch.app.nativeui.NativeLauncher;
import com.fleetwatch.app.nativeui.NativeTransport;

import java.io.ByteArrayInputStream;
import java.io.ByteArrayOutputStream;
import java.io.File;
import java.io.FileOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.net.HttpURLConnection;
import java.net.URI;
import java.net.URL;
import java.nio.charset.StandardCharsets;
import java.util.EnumSet;
import java.util.concurrent.Executor;
import java.util.concurrent.Executors;

public class MainActivity extends Activity {
    private NativeLauncher launcher;
    private boolean foreground;
    private boolean keepHomeVisible;
    private boolean openingDashboard;
    private static final String PREFS = "fw_app_prefs";
    private static final String KEY_URL = "server_url";
    private static final String KEY_PREVIOUS = "previous_server_url";
    private static final String KEY_PRIMARY = "failover_primary";
    private static final int HEALTH_INTERVAL_MS = 15000;
    private static final String KEY_RECENT = "recent_server_urls";
    private static final String PREF_PIP_ENABLED = "pip_enabled";
    private static final boolean DEFAULT_PIP_ENABLED = false;
    private static final boolean DEFAULT_MESSAGE_BUBBLES_ENABLED = true;
    private static final String PREF_AUTO_BUBBLE_ON_LEAVE = "auto_bubble_on_leave";
    private static final boolean DEFAULT_AUTO_BUBBLE_ON_LEAVE = true;
    private static final String MAIN_CONSOLE_THREAD_ID = "main-console";
    private static final String MAIN_CONSOLE_TITLE = "Main Console";
    private static final String BUBBLE_SENDER_NAME = "Orbis";
    private static final String FLOAT_BUBBLE_PREVIEW_TEXT = "Tap to open Orbis";
    private static final String TEST_BUBBLE_PREVIEW_TEXT = "Test message from Orbis";
    private static final int PIP_ASPECT_WIDTH = 2;
    private static final int PIP_ASPECT_HEIGHT = 3;
    private static final String APP_VERSION = BuildConfig.VERSION_NAME;
    private static final int CANVAS_BG_COLOR = 0xFF080A0E;
    private static final int ACCENT = 0xFF7DC9FC;
    private static final int CARD_BG_COLOR = 0xFF12151A;
    private static final int CARD_BORDER_COLOR = 0xFF1E2228;
    private static final int CARD_DETAIL_COLOR = 0xFFB7C5D9;
    private static final int OVERLAY_PADDING_DP = 20;
    private static final int CARD_SIDE_PADDING_DP = 24;
    private static final int CARD_TOP_PADDING_DP = 28;
    private static final int CARD_BOTTOM_PADDING_DP = 16;
    private static final int CARD_RADIUS_DP = 22;
    private static final int CARD_BORDER_DP = 1;
    private static final int DETAIL_TOP_PADDING_DP = 12;
    private static final int DETAIL_BOTTOM_PADDING_DP = 24;
    private static final int ACTION_RADIUS_DP = 24;
    private static final int ACTION_MIN_HEIGHT_DP = 48;
    private static final int BANNER_HEIGHT_DP = 36;
    private static final int TITLE_TEXT_SP = 22;
    private static final int BODY_TEXT_SP = 15;
    private static final int ACTION_TEXT_SP = 16;
    private static final int PROGRESS_HEIGHT_DP = 2;
    private static final float PROGRESS_START_FRACTION = 0.05f;
    private static final int PROGRESS_FADE_MS = 180;
    private static final float DISABLED_ACTION_ALPHA = 0.5f;
    private static final float FULL_PROGRESS_PERCENT = 100f;
    private static final int CONNECT_TIMEOUT_MS = 10_000;
    private static final int READ_TIMEOUT_MS = 20_000;
    private static final int RESPONSE_BUFFER_BYTES = 4096;
    private static final int MAX_REDIRECTS = 2;
    private static final int REQUEST_FILE_CHOOSER = 4001;
    private static final int MENU_ITEM_SETTINGS = 1;
    private static final int REQUEST_BUBBLE_PERMISSION = 4002;
    private static final int REQUEST_STARTUP_NOTIFICATIONS = 4005;
    private static final String PREF_ASKED_POST_NOTIFICATIONS = "asked_post_notifications";
    private static final String STATE_PENDING_FLOAT_BUBBLE = "pending_float_bubble";
    private static final String STATE_PENDING_BUBBLE_SETTINGS = "pending_bubble_settings";
    private static final java.util.concurrent.atomic.AtomicBoolean UPDATING =
            new java.util.concurrent.atomic.AtomicBoolean();
    private final UpdateGuard updateGuard = new UpdateGuard();
    private AlertDialog activeDialog;

    private void showDialogTracked(AlertDialog dialog) {
        if (activeDialog != null) activeDialog.dismiss();
        activeDialog = dialog;
        dialog.setOnDismissListener(closed -> {
            if (activeDialog == closed) activeDialog = null;
        });
        dialog.show();
    }

    private android.window.OnBackInvokedCallback backInvokedCallback;
    private boolean pendingFloatBubble;
    private boolean pendingBubbleSettings;
    View errorOverlay;
    private TextView errorTitle;
    private LinearLayout failoverBanner;
    private TextView failoverLabel;
    private final java.util.concurrent.ExecutorService healthWorker =
            Executors.newSingleThreadExecutor(task -> new Thread(task, "orbis-health"));
    private final Handler healthHandler = new Handler(Looper.getMainLooper());
    private final Runnable healthTick = new Runnable() {
        @Override public void run() {
            if (launcher == null) probeServers(false, false);
            else refreshHost();
            healthHandler.postDelayed(this, HEALTH_INTERVAL_MS);
        }
    };
    View progress;
    long lastBackMs = -1;
    private ConnectivityManager connectivity;
    private TextView errorDetail;
    private TextView errorAction;
    private TextView switchBack;
    final ConnectionStateDecider connectionState = new ConnectionStateDecider();
    long currentNavigationId;

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);

        FrameLayout root = new FrameLayout(this);
        root.setBackgroundColor(CANVAS_BG_COLOR);
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            getWindow().setDecorFitsSystemWindows(false);
            getWindow().setNavigationBarContrastEnforced(false);
        }
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            backInvokedCallback = this::onBackPressed;
            getOnBackInvokedDispatcher().registerOnBackInvokedCallback(
                    android.window.OnBackInvokedDispatcher.PRIORITY_DEFAULT, backInvokedCallback);
        }
        NativeLauncher.insets(root);
        LinearLayout content = new LinearLayout(this);
        content.setOrientation(LinearLayout.VERTICAL);
        failoverBanner = new LinearLayout(this);
        failoverBanner.setOrientation(LinearLayout.VERTICAL);
        failoverBanner.setBackgroundColor(CARD_BORDER_COLOR);
        LinearLayout strip = new LinearLayout(this);
        strip.setBackgroundColor(CARD_BG_COLOR);
        failoverBanner.addView(strip, LinearLayout.LayoutParams.MATCH_PARENT,
                dp(BANNER_HEIGHT_DP) - dp(CARD_BORDER_DP));
        failoverLabel = cardText("", BODY_TEXT_SP, ACCENT);
        failoverLabel.setSingleLine();
        failoverLabel.setEllipsize(TextUtils.TruncateAt.END);
        failoverLabel.setOnClickListener(v -> probeServers(true, false));
        strip.addView(failoverLabel, new LinearLayout.LayoutParams(
                0, LinearLayout.LayoutParams.MATCH_PARENT, 1));
        TextView dismiss = cardText("×", TITLE_TEXT_SP, CARD_DETAIL_COLOR);
        dismiss.setContentDescription("Dismiss and stay on this server");
        dismiss.setOnClickListener(v -> {
            connectionState.cancelProbe();
            getSharedPreferences(PREFS, MODE_PRIVATE).edit().remove(KEY_PRIMARY).apply();
            showFailoverBanner();
        });
        strip.addView(dismiss, dp(ACTION_MIN_HEIGHT_DP), LinearLayout.LayoutParams.MATCH_PARENT);
        content.addView(failoverBanner, LinearLayout.LayoutParams.MATCH_PARENT, dp(BANNER_HEIGHT_DP));
        mount(content);
        root.addView(content);
        errorOverlay = buildErrorOverlay();
        errorOverlay.setVisibility(View.GONE);
        root.addView(errorOverlay, new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT,
                FrameLayout.LayoutParams.MATCH_PARENT));
        showFailoverBanner();

        progress = new View(this);
        progress.setBackgroundColor(ACCENT);
        progress.setPivotX(0);
        progress.setVisibility(View.GONE);
        root.addView(progress, new FrameLayout.LayoutParams(
                FrameLayout.LayoutParams.MATCH_PARENT, dp(PROGRESS_HEIGHT_DP), Gravity.TOP));
        setContentView(root);
        updatePictureInPictureParams();
        if (launcher == null) loadSavedUrl();
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            PageBubbles.migrateLegacyPageChannelName(this);
        }
        if (savedInstanceState != null) {
            pendingFloatBubble = savedInstanceState.getBoolean(STATE_PENDING_FLOAT_BUBBLE, false);
            pendingBubbleSettings = savedInstanceState.getBoolean(STATE_PENDING_BUBBLE_SETTINGS, false);
        }
        if (openAlert(getIntent())) return;
        if (savedInstanceState == null && isNotificationPreferencesIntent(getIntent())) {
            handleNotificationPreferencesIntent(getIntent());
        } else if (savedInstanceState == null && !pendingFloatBubble && !pendingBubbleSettings) {
            requestNotificationsOnFirstLaunch();
        }
    }

    @Override
    protected void onSaveInstanceState(Bundle outState) {
        super.onSaveInstanceState(outState);
        outState.putBoolean(STATE_PENDING_FLOAT_BUBBLE, pendingFloatBubble);
        outState.putBoolean(STATE_PENDING_BUBBLE_SETTINGS, pendingBubbleSettings);
    }

    @Override
    protected void onNewIntent(Intent intent) {
        super.onNewIntent(intent);
        setIntent(intent);
        if (openAlert(intent)) return;
        if (isNotificationPreferencesIntent(intent)) {
            handleNotificationPreferencesIntent(intent);
        }
    }

    private static boolean isNotificationPreferencesIntent(Intent intent) {
        return intent != null
                && (intent.getFlags() & Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY) == 0
                && intent.hasCategory(android.app.Notification.INTENT_CATEGORY_NOTIFICATION_PREFERENCES);
    }

    private void handleNotificationPreferencesIntent(Intent intent) {
        if (intent == null) return;
        Intent consumed = new Intent(intent);
        consumed.removeCategory(android.app.Notification.INTENT_CATEGORY_NOTIFICATION_PREFERENCES);
        setIntent(consumed);
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            openOrRequestBubbleSettings();
        } else {
            showSettingsDialog();
        }
    }

    /** Android 13+ starts with notifications denied; ask once so the Main Console bubble can appear. */
    private void requestNotificationsOnFirstLaunch() {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU || !messageBubblesEnabled(this)) return;
        if (checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) == PackageManager.PERMISSION_GRANTED) return;
        android.content.SharedPreferences prefs = getSharedPreferences(PREFS, MODE_PRIVATE);
        if (prefs.getBoolean(PREF_ASKED_POST_NOTIFICATIONS, false)) return;
        prefs.edit().putBoolean(PREF_ASKED_POST_NOTIFICATIONS, true).apply();
        requestPermissions(new String[]{Manifest.permission.POST_NOTIFICATIONS}, REQUEST_STARTUP_NOTIFICATIONS);
    }

    void mount(LinearLayout content) {
        launcher = new NativeLauncher(this, content, healthWorker, this::showUrlDialog,
                this::showSettingsDialog, () -> openDashboard(new Intent(this, WebDashboardActivity.class)),
                () -> openDashboard(new Intent(this, PhoneDashboard.class)), this::showDialogTracked);
        launcher.bind(savedUrl(this));
    }

    private void openDashboard(Intent target) {
        String server = savedUrl(this);
        if (server.isEmpty()) { showUrlDialog(); return; }
        if (!transportAllowed(server)) { showVpnError(server); return; }
        if (!NativeLauncher.publish(this, server)) {
            Toast.makeText(this, "Cannot save dashboard address", Toast.LENGTH_LONG).show();
            return;
        }
        openingDashboard = true;
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) updatePictureInPictureParams();
        startActivity(target);
    }

    private boolean openAlert(Intent intent) {
        if (launcher == null || intent == null || intent.getAction() == null
                || !intent.getAction().startsWith(OrbisPushReceiver.OPEN_ALERT)) return false;
        // An exported activity accepts navigation only. Never read extras or perform an operation.
        setIntent(new Intent(this, MainActivity.class));
        if (activeDialog != null) activeDialog.dismiss();
        keepHomeVisible = true;
        errorOverlay.setVisibility(View.GONE);
        launcher.showNow();
        return true;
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
        SettingsSheet sheet = new SettingsSheet(this, "Settings", null);
        sheet.heading("Connection");
        sheet.action("Server URL", this::showUrlDialog);
        sheet.action("Reload", this::reloadPage);
        sheet.divider();
        boolean canFloat = Build.VERSION.SDK_INT >= Build.VERSION_CODES.R || isPipSupported();
        sheet.action("Floating & PiP  ›", canFloat ? this::showFloatingDialog : null);
        sheet.divider();
        sheet.heading("App Update · v" + APP_VERSION);
        sheet.action("Update APK", this::triggerApkUpdate);
        showDialogTracked(sheet.dialog());
    }

    private void showFloatingDialog() {
        SettingsSheet sheet = new SettingsSheet(this, "Floating & PiP", this::showSettingsDialog);
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            sheet.action("Float as Bubble", this::floatAsBubble);
            sheet.action("Android Bubbles: " + PageBubbles.bubblePreferenceLabel(this),
                    this::openOrRequestBubbleSettings);
            sheet.action("Message bubbles", () -> configureBubbles(true));
            sheet.action("Auto-float on leave: " + (isAutoBubbleOnLeaveEnabled() ? "On" : "Off"), () -> {
                boolean next = !isAutoBubbleOnLeaveEnabled();
                setAutoBubbleOnLeaveEnabled(next);
                Toast.makeText(this,
                        next ? "Auto-float bubble on leave enabled" : "Auto-float bubble on leave disabled",
                        Toast.LENGTH_SHORT).show();
            });
            sheet.action("Page bubbles", () -> configureBubbles(false));
            sheet.action("Test message bubble", this::testMessageBubble);
        }
        if (isPipSupported()) {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) sheet.divider();
            sheet.action("Enter PiP", this::enterPipMode);
            sheet.action("PiP: " + (isPipEnabled() ? "On" : "Off"), () -> {
                boolean next = !isPipEnabled();
                setPipEnabled(next);
                Toast.makeText(this,
                        next ? "Picture-in-Picture enabled" : "Picture-in-Picture disabled",
                        Toast.LENGTH_SHORT).show();
            });
        }
        showDialogTracked(sheet.dialog());
    }

    private final PhoneSettingsBridge phoneControls(PhoneDashboard host) {
        return new PhoneSettingsBridge(APP_VERSION,
                this::showSettingsDialog, this::showUrlDialog, this::persistServer,
                this::reloadPage, this::triggerApkUpdate,
                this::getPageBubblesEnabled, this::setPageBubblesEnabled,
                host::isVoiceInputAvailable, host::startVoiceInput,
                () -> {
                    getWindow().getDecorView().performHapticFeedback(HapticFeedbackConstants.CLOCK_TICK);
                },
                new PhoneSettingsBridge.MessageSettings() {
                    public boolean enabled() { return messageBubblesEnabled(MainActivity.this); }
                    public void setEnabled(boolean enabled) { setMessageBubblesEnabled(enabled); }
                    public boolean available() { return MessageBubbles.available(MainActivity.this); }
                    public boolean post(String json) { return postMessageBubble(BubbleMessage.parse(json)); }
                    public boolean test() { return testMessageBubble(); }
                    public boolean floatBubble() { return floatAsBubble(); }
                },
                new PhoneSettingsBridge.PipSettings() {
                    public boolean supported() { return isPipSupported(); }
                    public boolean enabled() { return isPipEnabled(); }
                    public void setEnabled(boolean enabled) { setPipEnabled(enabled); }
                    public boolean enter() { return enterPipMode(); }
                });
    }

    private boolean isPipSupported() {
        return getPackageManager().hasSystemFeature(PackageManager.FEATURE_PICTURE_IN_PICTURE);
    }

    private boolean isPipEnabled() {
        return isPipSupported()
                && getSharedPreferences(PREFS, MODE_PRIVATE).getBoolean(PREF_PIP_ENABLED, DEFAULT_PIP_ENABLED);
    }

    private void setPipEnabled(boolean enabled) {
        if (!isPipSupported()) return;
        getSharedPreferences(PREFS, MODE_PRIVATE).edit().putBoolean(PREF_PIP_ENABLED, enabled).apply();
        updatePictureInPictureParams();
    }

    private PictureInPictureParams buildPipParams() {
        PictureInPictureParams.Builder builder = new PictureInPictureParams.Builder()
                .setAspectRatio(new Rational(PIP_ASPECT_WIDTH, PIP_ASPECT_HEIGHT));
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            builder.setAutoEnterEnabled(!openingDashboard && isPipEnabled());
            builder.setSeamlessResizeEnabled(false);
        }
        return builder.build();
    }

    private void updatePictureInPictureParams() {
        if (!isPipSupported() || isFinishing() || isDestroyed()) return;
        try {
            setPictureInPictureParams(buildPipParams());
        } catch (IllegalStateException | UnsupportedOperationException ignored) {
        }
    }

    private boolean enterPipMode() {
        if (!isPipSupported() || isFinishing() || isDestroyed() || isInPictureInPictureMode()) {
            return false;
        }
        try {
            return enterPictureInPictureMode(buildPipParams());
        } catch (IllegalStateException | UnsupportedOperationException | SecurityException ignored) {
            return false;
        }
    }

    @Override
    protected void onUserLeaveHint() {
        super.onUserLeaveHint();
        if (openingDashboard || busy()) return;
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.S && isPipEnabled()) {
            enterPipMode();
            return;
        }
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R
                && !isPipEnabled()
                && isAutoBubbleOnLeaveEnabled()
                && messageBubblesEnabled(this)
                && MessageBubbles.available(this)) {
            postMessageBubble(new BubbleMessage(MAIN_CONSOLE_THREAD_ID, MAIN_CONSOLE_TITLE, BUBBLE_SENDER_NAME,
                    FLOAT_BUBBLE_PREVIEW_TEXT, true, false));
        }
    }

    boolean busy() { return false; }

    static boolean messageBubblesEnabled(Context context) {
        return Build.VERSION.SDK_INT >= Build.VERSION_CODES.R && context.getSharedPreferences(PREFS, MODE_PRIVATE)
                .getBoolean(MessageBubbles.PREF_ENABLED, DEFAULT_MESSAGE_BUBBLES_ENABLED);
    }

    private boolean isAutoBubbleOnLeaveEnabled() {
        return Build.VERSION.SDK_INT >= Build.VERSION_CODES.R && getSharedPreferences(PREFS, MODE_PRIVATE)
                .getBoolean(PREF_AUTO_BUBBLE_ON_LEAVE, DEFAULT_AUTO_BUBBLE_ON_LEAVE);
    }

    private void setAutoBubbleOnLeaveEnabled(boolean enabled) {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.R) return;
        getSharedPreferences(PREFS, MODE_PRIVATE).edit().putBoolean(PREF_AUTO_BUBBLE_ON_LEAVE, enabled).apply();
    }

    private boolean postMessageBubble(BubbleMessage message) {
        String entry = BubblePage.entryUrl(savedUrl(this));
        return messageBubblesEnabled(this) && entry != null
                && (!isCleartextUrl(entry) || hasActiveVpnTransport(this))
                && MessageBubbles.post(this, entry, message);
    }

    private boolean floatAsBubble() {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.R) return false;
        if (!messageBubblesEnabled(this)) {
            setMessageBubblesEnabled(true, false);
        }
        if (needsNotificationPermission()) {
            pendingFloatBubble = true;
            requestBubbleAccess();
            return false;
        }
        if (postMessageBubble(new BubbleMessage(MAIN_CONSOLE_THREAD_ID, MAIN_CONSOLE_TITLE, BUBBLE_SENDER_NAME,
                FLOAT_BUBBLE_PREVIEW_TEXT, true, false))) {
            if (PageBubbles.bubblesDisabled(this)) {
                Toast.makeText(this, "Turn on Bubbles in Android settings to float Orbis.",
                        Toast.LENGTH_LONG).show();
                openBubbleSettings();
                return true;
            }
            if (!PageBubbles.bubblesAllAllowed(this, MessageBubbles.CHANNEL_ID)) {
                Toast.makeText(this, "Tap the bubble button on the Main Console notification to float it.",
                        Toast.LENGTH_LONG).show();
            }
            moveTaskToBack(true);
            return true;
        }
        Toast.makeText(this, "Check the server connection and Android notification settings.",
                Toast.LENGTH_LONG).show();
        requestBubbleAccess();
        return false;
    }

    private boolean needsNotificationPermission() {
        return Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU
                && checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED;
    }

    private boolean testMessageBubble() {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.R) return false;
        if (!messageBubblesEnabled(this)) {
            configureBubbles(true);
            return false;
        }
        if (postMessageBubble(new BubbleMessage(MAIN_CONSOLE_THREAD_ID, MAIN_CONSOLE_TITLE, BUBBLE_SENDER_NAME,
                TEST_BUBBLE_PREVIEW_TEXT, true, false))) return true;
        Toast.makeText(this, "Check the server connection and Android bubble settings.", Toast.LENGTH_LONG).show();
        requestBubbleAccess();
        return false;
    }

    private void setMessageBubblesEnabled(boolean enabled) {
        setMessageBubblesEnabled(enabled, true);
    }

    private void setMessageBubblesEnabled(boolean enabled, boolean promptSettings) {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.R) return;
        getSharedPreferences(PREFS, MODE_PRIVATE).edit().putBoolean(MessageBubbles.PREF_ENABLED, enabled).apply();
        if (!enabled) MessageBubbles.clear(this);
        else if (promptSettings && (!MessageBubbles.available(this)
                || !PageBubbles.bubblesAllAllowed(this, MessageBubbles.CHANNEL_ID))) {
            openOrRequestBubbleSettings();
        }
    }

    private boolean getPageBubblesEnabled() {
        return Build.VERSION.SDK_INT >= Build.VERSION_CODES.R
                && getSharedPreferences(PREFS, MODE_PRIVATE).getBoolean(PageBubbles.PREF_ENABLED, false);
    }

    private void setPageBubblesEnabled(boolean enabled) {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.R) return;
        getSharedPreferences(PREFS, MODE_PRIVATE).edit().putBoolean(PageBubbles.PREF_ENABLED, enabled).apply();
        if (enabled) requestBubbleAccess();
    }

    private void openOrRequestBubbleSettings() {
        if (needsNotificationPermission()) {
            pendingBubbleSettings = true;
            requestPermissions(new String[]{Manifest.permission.POST_NOTIFICATIONS}, REQUEST_BUBBLE_PERMISSION);
        } else {
            openBubbleSettings();
        }
    }

    private void requestBubbleAccess() {
        if (needsNotificationPermission()) {
            requestPermissions(new String[]{Manifest.permission.POST_NOTIFICATIONS}, REQUEST_BUBBLE_PERMISSION);
        } else {
            openBubbleSettings();
        }
    }

    private void configureBubbles(boolean messages) {
        boolean enabled = messages ? messageBubblesEnabled(this) : getPageBubblesEnabled();
        PhoneSettingsBridge.BubbleSetting setter = messages
                ? this::setMessageBubblesEnabled : this::setPageBubblesEnabled;
        AlertDialog.Builder dialog = new AlertDialog.Builder(this)
                .setTitle(messages ? "Message bubbles" : "Page bubbles")
                .setMessage((messages ? "Show chat replies in Android notifications and floating bubbles."
                        : "Open mobile navigation tabs over other apps.")
                        + " Allow all conversations to bubble in Android settings.")
                .setNegativeButton(R.string.action_cancel, null)
                .setPositiveButton(enabled ? "Android settings" : "Enable", (d, which) -> {
                    if (enabled) openOrRequestBubbleSettings();
                    else setter.set(true);
                });
        if (enabled) dialog.setNeutralButton("Disable", (d, w) -> setter.set(false));
        showDialogTracked(dialog.create());
    }

    private void openBubbleSettings() {
        try {
            startActivity(new Intent(Settings.ACTION_APP_NOTIFICATION_BUBBLE_SETTINGS)
                    .putExtra(Settings.EXTRA_APP_PACKAGE, getPackageName()));
        } catch (ActivityNotFoundException | SecurityException unavailable) {
            openAppNotificationSettings();
        }
    }

    private void openAppNotificationSettings() {
        try {
            startActivity(new Intent(Settings.ACTION_APP_NOTIFICATION_SETTINGS)
                    .putExtra(Settings.EXTRA_APP_PACKAGE, getPackageName()));
        } catch (ActivityNotFoundException | SecurityException unavailable) {
            Toast.makeText(this, "Check Bubbles in Android notification settings", Toast.LENGTH_LONG).show();
        }
    }

    @Override
    public void onRequestPermissionsResult(int code, String[] permissions, int[] results) {
        super.onRequestPermissionsResult(code, permissions, results);
        boolean startup = code == REQUEST_STARTUP_NOTIFICATIONS;
        if (code != REQUEST_BUBBLE_PERMISSION && !startup) return;
        boolean floatPending = pendingFloatBubble;
        boolean settingsPending = pendingBubbleSettings;
        pendingFloatBubble = false;
        pendingBubbleSettings = false;
        if (results == null || results.length == 0) return;
        if (results[0] == PackageManager.PERMISSION_GRANTED) {
            if (Build.VERSION.SDK_INT < Build.VERSION_CODES.R) return;
            try {
                PageBubbles.ensureChannel(this, MessageBubbles.CHANNEL_ID);
                if (floatPending) floatAsBubble();
                else if (settingsPending || (!startup && PageBubbles.bubblesDisabled(this))) openBubbleSettings();
            } catch (RuntimeException unavailable) {
                // Notification policy can change while the permission dialog is open; settings stay reachable.
            }
        } else if (!startup || floatPending || settingsPending) {
            Toast.makeText(this, "Bubbles need notifications. You can enable them in Android settings.",
                    Toast.LENGTH_LONG).show();
            if (settingsPending) {
                openAppNotificationSettings();
            }
        }
    }

    void reloadPage() { loadSavedUrl(); }

    void triggerApkUpdate() {
        if (isFinishing() || isDestroyed()) return;
        String base = savedUrl(this);
        if (!isValidUrl(base)) {
            Toast.makeText(
                    this,
                    "Set a valid https:// or Tailscale IP Orbis URL first",
                    Toast.LENGTH_LONG).show();
            showUrlDialog();
            return;
        }
        if (!ApkUpdateVerifier.isValidHttpsUrl(base)) {
            Toast.makeText(
                    this,
                    "In-app APK updates require an https:// Orbis URL",
                    Toast.LENGTH_LONG).show();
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
            if (!UpdateGuard.launch(() -> startActivity(intent))) {
                Toast.makeText(this, "Cannot open installation settings", Toast.LENGTH_LONG).show();
            }
            return;
        }
        if (!UPDATING.compareAndSet(false, true)) {
            Toast.makeText(this, "Update already in progress...", Toast.LENGTH_SHORT).show();
            return;
        }
        Toast.makeText(this, "Updating Fleet Watch...", Toast.LENGTH_SHORT).show();
        while (base.endsWith("/")) {
            base = base.substring(0, base.length() - 1);
        }
        final String trustedBase = base;
        Context app = getApplicationContext();
        UpdateGuard guard = updateGuard;
        new Thread(() -> downloadAndInstallApk(app, guard, trustedBase), "fw-apk-updater").start();
    }

    private static final class ValidatedConnection {
        final HttpURLConnection conn;
        final String finalUrl;

        ValidatedConnection(HttpURLConnection conn, String finalUrl) {
            this.conn = conn;
            this.finalUrl = finalUrl;
        }
    }

    private static ValidatedConnection openValidatedConnection(String trustedOriginUrl, String initialUrl)
            throws IOException {
        String currentUrl = initialUrl;
        for (int redirects = 0; ; redirects++) {
            if (!ApkUpdateVerifier.isSameOrigin(trustedOriginUrl, currentUrl)) {
                throw new SecurityException("Rejected non-HTTPS or cross-origin update URL");
            }
            HttpURLConnection conn = (HttpURLConnection) new URL(currentUrl).openConnection();
            conn.setInstanceFollowRedirects(false);
            conn.setConnectTimeout(CONNECT_TIMEOUT_MS);
            conn.setReadTimeout(READ_TIMEOUT_MS);
            conn.setRequestMethod("GET");
            int code = conn.getResponseCode();
            if (code == HttpURLConnection.HTTP_OK) {
                return new ValidatedConnection(conn, currentUrl);
            }
            if (code >= HttpURLConnection.HTTP_MULT_CHOICE && code < HttpURLConnection.HTTP_BAD_REQUEST) {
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

    private static String readBoundedText(InputStream in, long maxBytes) throws IOException {
        ByteArrayOutputStream out = new ByteArrayOutputStream();
        byte[] buf = new byte[RESPONSE_BUFFER_BYTES];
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

    private static void downloadAndInstallApk(Context app, UpdateGuard guard, String trustedBaseUrl) {
        File stagedApk = null;
        try {
            if (!ApkUpdateVerifier.isValidHttpsUrl(trustedBaseUrl)) {
                throw new SecurityException("In-app APK updates require an https:// Orbis URL");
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

            if (!guard.active()) return;
            stagedApk = File.createTempFile("fw-update-", ".apk", app.getCacheDir());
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

            if (guard.active()) {
                ApkInstaller.install(app, app.getPackageManager().getPackageInstaller(), guard, stagedApk);
            }
        } catch (Exception e) {
            final String err = e.getMessage() != null ? e.getMessage() : e.getClass().getSimpleName();
            new Handler(Looper.getMainLooper()).post(() -> guard.runIfActive(() ->
                    Toast.makeText(app, "Update failed: " + err, Toast.LENGTH_LONG).show()));
        } finally {
            if (stagedApk != null) {
                // Best-effort cleanup of staged APK after PackageInstaller copy or failure.
                //noinspection ResultOfMethodCallIgnored
                stagedApk.delete();
            }
            UPDATING.set(false);
        }
    }

    private GradientDrawable rounded(int color, int radius) {
        GradientDrawable background = new GradientDrawable();
        background.setColor(color);
        background.setCornerRadius(dp(radius));
        return background;
    }

    private TextView cardText(String label, int size, int color) {
        TextView text = new TextView(this);
        text.setText(label);
        text.setTextSize(size);
        text.setTextColor(color);
        text.setGravity(Gravity.CENTER);
        return text;
    }

    private View buildErrorOverlay() {
        ScrollView overlay = new ScrollView(this);
        overlay.setFillViewport(true);
        overlay.setBackgroundColor(CANVAS_BG_COLOR);
        LinearLayout center = new LinearLayout(this);
        center.setGravity(Gravity.CENTER);
        int padding = dp(OVERLAY_PADDING_DP);
        center.setPadding(padding, padding, padding, padding);
        overlay.addView(center);

        LinearLayout card = new LinearLayout(this);
        card.setOrientation(LinearLayout.VERTICAL);
        int side = dp(CARD_SIDE_PADDING_DP);
        card.setPadding(side, dp(CARD_TOP_PADDING_DP), side, dp(CARD_BOTTOM_PADDING_DP));
        GradientDrawable surface = rounded(CARD_BG_COLOR, CARD_RADIUS_DP);
        surface.setStroke(dp(CARD_BORDER_DP), CARD_BORDER_COLOR);
        card.setBackground(surface);
        center.addView(card, LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT);

        errorTitle = cardText("", TITLE_TEXT_SP, Color.WHITE);
        errorTitle.setAccessibilityLiveRegion(View.ACCESSIBILITY_LIVE_REGION_POLITE);
        card.addView(errorTitle);
        errorDetail = cardText("", BODY_TEXT_SP, CARD_DETAIL_COLOR);
        errorDetail.setPadding(0, dp(DETAIL_TOP_PADDING_DP), 0, dp(DETAIL_BOTTOM_PADDING_DP));
        card.addView(errorDetail);
        errorAction = cardText("Retry", ACTION_TEXT_SP, CANVAS_BG_COLOR);
        errorAction.setBackground(rounded(ACCENT, ACTION_RADIUS_DP));
        errorAction.setMinHeight(dp(ACTION_MIN_HEIGHT_DP));
        card.addView(errorAction);
        LinearLayout links = new LinearLayout(this);
        links.setOrientation(LinearLayout.HORIZONTAL);
        addErrorLink(links, "Server", v -> showUrlDialog());
        addErrorLink(links, "Settings", v -> showSettingsDialog());
        switchBack = addErrorLink(links, "Switch Back", v -> probeServers(true, false));
        card.addView(links);
        return overlay;
    }

    private TextView addErrorLink(LinearLayout row, String label, View.OnClickListener click) {
        TextView link = cardText(label, BODY_TEXT_SP, ACCENT);
        link.setMinHeight(dp(ACTION_MIN_HEIGHT_DP));
        link.setOnClickListener(click);
        row.addView(link, new LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1));
        return link;
    }

    private void showVpnError(String server) {
        ConnectionStateDecider.Decision error = connectionState.onVpnLost(currentNavigationId, server);
        if (error != null) renderOfflineError(server, error, null, "");
    }

    void showOfflineError(int code, boolean tlsFailure, Uri failed, CharSequence summary) {
        String url = savedUrl(this);
        ConnectionStateDecider.Decision decision = connectionState.onMainFrameError(
                currentNavigationId, url, failed == null ? null : failed.toString(), code, tlsFailure);
        if (decision == null) return;
        renderOfflineError(url, decision, failed, summary);
        if (decision.retryTransport) probeServers(false, false);
    }

    void renderOfflineError(String url, ConnectionStateDecider.Decision decision,
                                    Uri failed, CharSequence summary) {
        progress.animate().cancel();
        progress.setVisibility(View.GONE);
        offline();
        errorAction.setEnabled(true);
        errorAction.setAlpha(1f);
        errorAction.setText("Retry");
        errorAction.setOnClickListener(v -> loadSavedUrl());
        switch (decision.action) {
            case SET_SERVER_URL:
                errorTitle.setText("Connect to Orbis");
                errorDetail.setText("Enter your server address to get started.");
                errorAction.setText("Set server URL");
                errorAction.setOnClickListener(v -> showUrlDialog());
                break;
            case CHECK_SERVER_CERTIFICATE:
                errorTitle.setText("Certificate error");
                errorDetail.setText("Check your server address and certificate before retrying.");
                break;
            default:
                errorTitle.setText("Orbis is offline");
                errorDetail.setText(decision.showTailscaleGuidance
                        ? "Check that Tailscale is on and your server is online."
                        : "Check your connection and make sure your server is online.");
        }
        if (!url.isEmpty()) {
            String address = failed == null ? url : failed.buildUpon().clearQuery().fragment(null).build().toString();
            errorDetail.setText(address + "\n" + summary + "\n" + errorDetail.getText());
        }
        if (!keepHomeVisible) errorOverlay.setVisibility(View.VISIBLE);
    }

    static boolean isCleartextUrl(String url) {
        if (url == null) {
            return false;
        }
        String scheme = Uri.parse(url.trim()).getScheme();
        return "http".equalsIgnoreCase(scheme);
    }

    static boolean hasActiveVpnTransport(Context context) {
        return NativeTransport.hasActiveVpnTransport(context);
    }

    private String primaryServer() {
        String url = getSharedPreferences(PREFS, MODE_PRIVATE).getString(KEY_PRIMARY, "");
        return isValidUrl(url) ? url : "";
    }

    private void showFailoverBanner() {
        String primary = primaryServer();
        int visibility = primary.isEmpty() ? View.GONE : View.VISIBLE;
        failoverBanner.setVisibility(visibility);
        switchBack.setVisibility(visibility);
        if (primary.isEmpty()) return;
        String active = Uri.parse(savedUrl(this)).getAuthority();
        String target = Uri.parse(primary).getAuthority();
        failoverLabel.setText("Switch back · " + active + " → " + target);
        failoverLabel.setContentDescription("Using " + active + ". Switch back to " + target);
        switchBack.setContentDescription("Switch back to " + target);
    }

    private boolean transportAllowed(String url) {
        return !isCleartextUrl(url) || hasActiveVpnTransport(this);
    }

    private int healthStatus(String url) throws IOException {
        if (!transportAllowed(url)) throw new IOException("VPN unavailable");
        return NativeTransport.healthStatus(url);
    }

    void probeServers(boolean switchBack, boolean disconnected) {
        if (isDestroyed() || isFinishing()) return;
        ServerHistory history = serverHistory();
        String primary = primaryServer();
        ConnectionStateDecider.Probe probe = connectionState.beginProbe(
                history, switchBack ? primary : null, disconnected);
        if (probe == null) return;
        healthWorker.execute(() -> {
            probe.check(this::healthStatus);
            runOnUiThread(() -> {
                if (isFinishing() || isDestroyed()) return;
                switch (probe.finish(savedUrl(this), this::transportAllowed)) {
                    case SWITCH:
                        String original = primary.isEmpty() ? history.current : primary;
                        String selected = probe.selected();
                        persistServer(selected, ApkUpdateVerifier.isSameOrigin(original, selected) ? "" : original);
                        loadSavedUrl();
                        break;
                    case RETRY_CURRENT:
                        loadSavedUrl();
                        break;
                    case UNAVAILABLE:
                        if (switchBack) Toast.makeText(this, "Primary still offline", Toast.LENGTH_SHORT).show();
                        break;
                    case IGNORE:
                        break;
                }
            });
        });
    }

    void loadSavedUrl() {
        keepHomeVisible = false;
        healthBlocked = false;
        connectionState.onLoadRequested();
        String saved = savedUrl(this);
        if (launcher != null) launcher.bind(saved);
        if (saved.isEmpty()) {
            ConnectionStateDecider.Decision setup = ConnectionStateDecider.decide(false, 0, false, saved);
            if (connectionState.onMainFrameFailure(currentNavigationId, setup)) {
                renderOfflineError(saved, setup, null, "");
            }
            showUrlDialog();
            return;
        }
        if (isCleartextUrl(saved) && !hasActiveVpnTransport(this)) {
            showVpnError(saved);
            return;
        }
        if (errorOverlay.getVisibility() == View.VISIBLE) {
            errorTitle.setText("Reconnecting\u2026");
            errorDetail.setText(saved);
            errorAction.setEnabled(false);
            errorAction.setAlpha(DISABLED_ACTION_ALPHA);
        }
        load(saved);
    }

    void offline() { launcher.offline(); }

    private boolean healthBlocked;

    private void refreshHost() {
        String saved = savedUrl(this);
        if (launcher.bind(saved)) {
            healthBlocked = false;
            errorOverlay.setVisibility(View.GONE);
        }
        if (healthBlocked || connectionState.probeInFlight()) return;
        if (!saved.isEmpty() && transportAllowed(saved)) load(saved);
        else if (!saved.isEmpty()) showVpnError(saved);
        else launcher.offline();
    }

    void load(String saved) {
        if (!foreground) return;
        currentNavigationId = connectionState.onNavigationStarted(saved, saved);
        long id = currentNavigationId;
        healthWorker.execute(() -> {
            int result;
            try { result = healthStatus(saved); }
            catch (javax.net.ssl.SSLException tls) { result = ConnectionStateDecider.ERROR_FAILED_SSL_HANDSHAKE; }
            catch (IOException | RuntimeException unreachable) { result = ConnectionStateDecider.ERROR_CONNECT; }
            int code = result;
            runOnUiThread(() -> {
                if (!foreground || id != currentNavigationId || !saved.equals(savedUrl(this))) return;
                if (!transportAllowed(saved)) { showVpnError(saved); return; }
                if (code == HttpURLConnection.HTTP_OK) {
                    errorOverlay.setVisibility(View.GONE);
                    keepHomeVisible = false;
                    connectionState.onOnline();
                    launcher.online();
                } else {
                    healthBlocked = code == ConnectionStateDecider.ERROR_FAILED_SSL_HANDSHAKE
                            || code == HttpURLConnection.HTTP_UNAUTHORIZED || code == HttpURLConnection.HTTP_FORBIDDEN;
                    showOfflineError(code, false, Uri.parse(saved), code > 0 ? "HTTP " + code : "");
                    if (code >= 500) probeServers(false, true);
                }
            });
        });
    }

    static String savedUrl(Context context) {
        if (context instanceof WebDashboardActivity) return NativeLauncher.dashboardOrigin((Activity) context);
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

    private ServerHistory serverHistory() {
        SharedPreferences prefs = getSharedPreferences(PREFS, MODE_PRIVATE);
        return new ServerHistory(savedUrl(this), prefs.getString(KEY_PREVIOUS, ""), prefs.getString(KEY_RECENT, ""));
    }

    private void saveServer(String candidate) {
        persistServer(candidate);
        loadSavedUrl();
    }

    private void persistServer(String candidate) {
        persistServer(candidate, "");
    }

    private void persistServer(String candidate, String primary) {
        connectionState.cancelProbe();
        ServerHistory history = serverHistory().switchTo(candidate);
        if (!NativeLauncher.publish(this, history.current)) {
            Toast.makeText(this, "Cannot save dashboard address", Toast.LENGTH_LONG).show();
            return;
        }
        if (messageBubblesEnabled(this) && !history.current.equals(savedUrl(this))) {
            MessageBubbles.clear(this);
        }
        getSharedPreferences(PREFS, MODE_PRIVATE).edit()
                .putString(KEY_URL, history.current)
                .putString(KEY_PREVIOUS, history.previous())
                .putString(KEY_RECENT, history.encode())
                .putString(KEY_PRIMARY, primary)
                .apply();
        showFailoverBanner();
    }

    private void showUrlDialog() {
        ServerHistory history = serverHistory();
        showDialogTracked(NativeLauncher.picker(this, APP_VERSION, history.current, history.recent, this::saveServer));
    }

    // VPN routes can arrive after capabilities, or change without replacing the default network.
    private final class ReconnectCallback extends ConnectivityManager.NetworkCallback implements Runnable {
        @Override public void onAvailable(Network network) { refresh(); }
        @Override public void onLost(Network network) { refresh(); }
        @Override public void onCapabilitiesChanged(Network network, NetworkCapabilities caps) { refresh(); }
        @Override public void onLinkPropertiesChanged(Network network, LinkProperties links) { refresh(); }

        private void refresh() {
            // Sample outside the callback, after queued events from the departing network.
            healthHandler.removeCallbacks(this);
            healthHandler.post(this);
        }

        @Override public void run() {
            if ((this != networkCallback && this != vpnCallback) || isFinishing() || isDestroyed()) return;
            Network active;
            NetworkCapabilities caps;
            try {
                active = connectivity.getActiveNetwork();
                caps = active == null ? null : connectivity.getNetworkCapabilities(active);
            } catch (RuntimeException unavailable) {
                return; // The foreground health check can still recover.
            }
            EnumSet<Transport> transports = EnumSet.noneOf(Transport.class);
            if (caps != null) {
                if (caps.hasTransport(NetworkCapabilities.TRANSPORT_VPN)) transports.add(Transport.VPN);
                if (caps.hasTransport(NetworkCapabilities.TRANSPORT_WIFI)) transports.add(Transport.WIFI);
                if (caps.hasTransport(NetworkCapabilities.TRANSPORT_CELLULAR)) transports.add(Transport.CELLULAR);
            }
            if (hasActiveVpnTransport(MainActivity.this)) transports.add(Transport.TAILSCALE);
            if (connectionState.onNetworkChanged(active == null ? 0 : active.getNetworkHandle(),
                    transports, caps != null && caps.hasCapability(NetworkCapabilities.NET_CAPABILITY_VALIDATED),
                    isCleartextUrl(savedUrl(MainActivity.this)))) {
                loadSavedUrl();
            }
        }
    }

    private ReconnectCallback networkCallback;
    private ReconnectCallback vpnCallback;

    @Override
    protected void onResume() {
        super.onResume();
        foreground = true;
        openingDashboard = false;
        showFailoverBanner();
        connectionState.setForeground(true);
        healthTick.run();
        updatePictureInPictureParams();
        connectivity = getSystemService(ConnectivityManager.class);
        if (connectivity == null) return;
        try {
            networkCallback = new ReconnectCallback();
            connectivity.registerDefaultNetworkCallback(networkCallback, healthHandler);
        } catch (RuntimeException unavailable) {
            networkCallback = null;
        }
        try {
            vpnCallback = new ReconnectCallback();
            NetworkRequest vpn = new NetworkRequest.Builder()
                    .removeCapability(NetworkCapabilities.NET_CAPABILITY_NOT_VPN)
                    .addTransportType(NetworkCapabilities.TRANSPORT_VPN).build();
            connectivity.registerNetworkCallback(vpn, vpnCallback, healthHandler);
        } catch (RuntimeException unavailable) {
            vpnCallback = null;
        }
    }

    private void unregister(ReconnectCallback callback) {
        if (callback == null || connectivity == null) return;
        try { connectivity.unregisterNetworkCallback(callback); }
        catch (IllegalArgumentException ignored) { /* Already unregistered. */ }
    }

    @Override
    protected void onPause() {
        lastBackMs = -1;
        foreground = false;
        healthHandler.removeCallbacks(healthTick);
        connectionState.setForeground(false);
        unregister(networkCallback);
        unregister(vpnCallback);
        networkCallback = vpnCallback = null;
        connectivity = null;
        super.onPause();
    }

    @Override
    protected void onDestroy() {
        updateGuard.cancel();
        if (activeDialog != null) activeDialog.dismiss();
        activeDialog = null;
        connectionState.setForeground(false);
        healthHandler.removeCallbacks(healthTick);
        if (launcher != null) launcher.close();
        healthWorker.shutdown();
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU && backInvokedCallback != null) {
            getOnBackInvokedDispatcher().unregisterOnBackInvokedCallback(backInvokedCallback);
            backInvokedCallback = null;
        }
        if (progress != null) {
            progress.animate().cancel();
        }
        super.onDestroy();
    }

    @Override
    public void onBackPressed() {
        if (errorOverlay.getVisibility() == View.VISIBLE) {
            if (launcher != null) {
                keepHomeVisible = true;
                errorOverlay.setVisibility(View.GONE);
            } else showUrlDialog();
            return;
        }
        long nowMs = SystemClock.elapsedRealtime();
        if (ConnectionStateDecider.shouldExit(lastBackMs, nowMs)) {
            finish();
        } else {
            lastBackMs = nowMs;
            Toast.makeText(this, "Press back again to exit", Toast.LENGTH_SHORT).show();
        }
    }

    int dp(int value) {
        float density = getResources().getDisplayMetrics().density;
        return Math.round(value * density);
    }

    // Private, opt-in host for phone APIs, microphone and file selection. The exported
    // launcher cannot switch to this implementation through an intent or saved state.
    public static final class PhoneDashboard extends MainActivity {
        // CookieManager.flush blocks on disk. Serialize lifecycle writes without
        // retaining an Activity or delaying the foreground/bubble transition.
        private static final Executor COOKIE_WRITES = Executors.newSingleThreadExecutor();

        private WebView webView;
        private ValueCallback<Uri[]> pendingFileChooserCallback;
        private PermissionRequest pendingAudioPermissionRequest;
        private boolean voiceRecognitionInFlight;
        private String currentNavigationUrl = "";

        private final PhoneSettingsBridge phoneSettings = super.phoneControls(this);

        @Override void mount(LinearLayout content) {
            webView = new WebView(this);
            webView.setBackgroundColor(CANVAS_BG_COLOR);
            configureWebView(webView);
            content.addView(webView, new LinearLayout.LayoutParams(
                    LinearLayout.LayoutParams.MATCH_PARENT, 0, 1));
        }

        @Override void load(String saved) {
            if (webView != null) webView.loadUrl(saved);
        }

        @Override void offline() {
            if (webView != null) {
                webView.stopLoading();
                webView.setVisibility(View.INVISIBLE);
            }
        }

        private void configureWebView(WebView view) {
            WebSettings settings = view.getSettings();
            settings.setUserAgentString(settings.getUserAgentString() + " OrbisNativeFailover");
            settings.setJavaScriptEnabled(true);
            settings.setDomStorageEnabled(true);
            settings.setDatabaseEnabled(true);
            settings.setLoadsImagesAutomatically(true);
            settings.setUseWideViewPort(true);
            settings.setLoadWithOverviewMode(true);
            settings.setBuiltInZoomControls(false);
            settings.setDisplayZoomControls(false);
            settings.setAllowFileAccess(false);
            settings.setAllowContentAccess(false);
            settings.setMixedContentMode(WebSettings.MIXED_CONTENT_NEVER_ALLOW);

            CookieManager cookies = CookieManager.getInstance();
            cookies.setAcceptCookie(true);
            cookies.setAcceptThirdPartyCookies(view, false);

            view.setWebChromeClient(new WebChromeClient() {
                @Override
                public void onProgressChanged(WebView web, int percent) {
                    if (progress.getVisibility() == View.VISIBLE) {
                        progress.setScaleX(Math.max(progress.getScaleX(), percent / FULL_PROGRESS_PERCENT));
                    }
                }

                @Override
                public boolean onJsPrompt(WebView web, String url, String message, String value,
                                          JsPromptResult result) {
                    if ("FleetWatchAndroid.failover".equals(message)) {
                        String saved = savedUrl(PhoneDashboard.this);
                        boolean allowed = !isFinishing() && !isDestroyed() && web == webView
                                && PhoneSettingsBridge.isAllowed(saved, url, web.getUrl(),
                                        !isCleartextUrl(saved) || hasActiveVpnTransport(PhoneDashboard.this));
                        result.confirm(Boolean.toString(allowed));
                        if (allowed) probeServers(false, "drain".equals(value));
                        return true;
                    }
                    if (message != null && message.startsWith(PhoneSettingsBridge.PREFIX)) {
                        runOnUiThread(() -> {
                            String server = savedUrl(PhoneDashboard.this);
                            boolean transportAllowed = !isCleartextUrl(server)
                                    || hasActiveVpnTransport(PhoneDashboard.this);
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
                    String server = savedUrl(PhoneDashboard.this);
                    boolean enabled = Build.VERSION.SDK_INT >= Build.VERSION_CODES.R
                            && getSharedPreferences(PREFS, MODE_PRIVATE).getBoolean(PageBubbles.PREF_ENABLED, false)
                            && BubblePage.isDocument(server, url) && BubblePage.isDocument(server, web.getUrl())
                            && (!isCleartextUrl(server) || hasActiveVpnTransport(PhoneDashboard.this));
                    result.confirm(Boolean.toString(enabled && PageBubbles.handle(PhoneDashboard.this, probe, value)));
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

                    if (FileChooserHelper.launch(PhoneDashboard.this, fileChooserParams, REQUEST_FILE_CHOOSER)) {
                        return true;
                    }
                    pendingFileChooserCallback.onReceiveValue(null);
                    pendingFileChooserCallback = null;
                    Toast.makeText(
                        PhoneDashboard.this,
                        "No file picker available on this device",
                        Toast.LENGTH_SHORT
                    ).show();
                    return true; // We already cancelled the callback. WebView must not cancel it again.
                }
            });
            WebShellClient webShell = new WebShellClient(this);
            view.setWebViewClient(new WebViewClient() {
                @Override
                public boolean onRenderProcessGone(WebView web, android.webkit.RenderProcessGoneDetail detail) {
                    return WebViewRecovery.rendererGone(webView, web, () -> {
                        webView = null;
                        WebViewLifecycle.rendererGone(web);
                    }, () -> {
                        WebViewLifecycle.recover(PhoneDashboard.this);
                    });
                }

                @Override
                public WebResourceResponse shouldInterceptRequest(WebView v, WebResourceRequest request) {
                    Uri uri = request != null ? request.getUrl() : null;
                    String saved = savedUrl(PhoneDashboard.this);
                    String url = uri != null ? uri.toString() : null;
                    boolean allowed = uri != null && !saved.isEmpty() && (request.isForMainFrame()
                            ? MicBridge.isSameOriginIgnoringFragment(saved, url)
                            : BubblePage.isAllowedSubresource(saved, url));
                    boolean cleartextBlocked = uri != null && "http".equalsIgnoreCase(uri.getScheme())
                            && !hasActiveVpnTransport(PhoneDashboard.this);
                    if (!allowed || cleartextBlocked) {
                        return new WebResourceResponse(
                                "text/plain",
                                "utf-8",
                                HttpURLConnection.HTTP_FORBIDDEN,
                                allowed && cleartextBlocked && request.isForMainFrame()
                                        ? connectionState.vpnBlockedReason : "Forbidden",
                                java.util.Collections.emptyMap(),
                                new ByteArrayInputStream(new byte[0]));
                    }
                    return webShell.intercept(saved, request);
                }

                @Override
                public boolean shouldOverrideUrlLoading(WebView v, WebResourceRequest request) {
                    Uri uri = request != null ? request.getUrl() : null;
                    String saved = savedUrl(PhoneDashboard.this);
                    if (uri != null && !saved.isEmpty()
                            && ApkUpdateVerifier.isSameOrigin(saved, uri.toString())) {
                        if ("/download/fleet-watch.apk".equals(uri.getEncodedPath())) {
                            if (!request.isForMainFrame()) return true;
                            triggerApkUpdate();
                            return true;
                        }
                        return false;
                    }
                    if (uri != null && request.isForMainFrame() && request.hasGesture()
                            && ApkUpdateVerifier.isReleaseLink(uri.toString())) {
                        try {
                            startActivity(new Intent(Intent.ACTION_VIEW, uri)
                                    .addCategory(Intent.CATEGORY_BROWSABLE));
                        } catch (android.content.ActivityNotFoundException | SecurityException unavailable) {
                            Toast.makeText(PhoneDashboard.this, "Cannot open release link", Toast.LENGTH_SHORT).show();
                        }
                    }
                    return true;
                }

                @Override
                public void onPageStarted(WebView v, String url, android.graphics.Bitmap favicon) {
                    super.onPageStarted(v, url, favicon);
                    long id = connectionState.onNavigationStarted(savedUrl(PhoneDashboard.this), url);
                    if (id < 0) return;
                    clearPendingAudioPermissionRequest();
                    currentNavigationUrl = url;
                    currentNavigationId = id;
                    lastBackMs = -1;
                    progress.animate().cancel();
                    progress.setScaleX(PROGRESS_START_FRACTION);
                    progress.setAlpha(1f);
                    progress.setVisibility(View.VISIBLE);
                }

                @Override
                public void onPageFinished(WebView v, String url) {
                    super.onPageFinished(v, url);
                    String server = savedUrl(PhoneDashboard.this);
                    if (!MicBridge.isSameOriginIgnoringFragment(server, url)) return;
                    progress.setScaleX(1f);
                    progress.animate().alpha(0f).setDuration(PROGRESS_FADE_MS)
                            .withEndAction(() -> progress.setVisibility(View.GONE)).start();
                    ConnectionStateDecider.PageFinish page = connectionState.onPageFinished(
                            currentNavigationId, currentNavigationUrl, server, url, v.getUrl(),
                            !isCleartextUrl(server) || hasActiveVpnTransport(PhoneDashboard.this));
                    if (page.transportFailure != null) {
                        renderOfflineError(server, page.transportFailure, null, "");
                        return;
                    }
                    if (page.injectPhoneSettings) {
                        v.evaluateJavascript(PhoneSettingsBridge.script(
                                org.json.JSONObject.quote(BubblePage.entryUrl(server))), null);
                        dispatchPipModeToWeb(isInPictureInPictureMode());
                    }
                    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R && page.attachBubbles) {
                        BubbleWebView.attach(v, server, null, null);
                    }
                    if (page.clearOverlay && webView != null) {
                        webView.setVisibility(View.VISIBLE);
                        errorOverlay.setVisibility(View.GONE);
                    }
                }

                @Override
                public void onReceivedError(WebView v, WebResourceRequest request, WebResourceError error) {
                    if (request != null && request.isForMainFrame()) {
                        int code = error != null ? error.getErrorCode() : 0;
                        showOfflineError(code, false,
                                request.getUrl(), error != null ? error.getDescription() : "Connection failed");
                    }
                }

                @Override
                public void onReceivedHttpError(WebView v, WebResourceRequest request, WebResourceResponse response) {
                    if (!request.isForMainFrame()) return;
                    int status = response.getStatusCode();
                    if (status < HttpURLConnection.HTTP_BAD_REQUEST) return;
                    String server = savedUrl(PhoneDashboard.this);
                    String url = request.getUrl().toString();
                    ConnectionStateDecider.Decision error = connectionState.onMainFrameHttpError(
                            currentNavigationId, server, url, status, response.getReasonPhrase());
                    if (error == null) return;
                    renderOfflineError(server, error, request.getUrl(), error.retryTransport ? "" : "HTTP " + status);
                    if (status >= 500) probeServers(false, false);
                }

                @Override
                public void onReceivedSslError(WebView v, SslErrorHandler handler, SslError error) {
                    handler.cancel();
                    String failingUrl = error != null ? error.getUrl() : null;
                    if (failingUrl != null) {
                        showOfflineError(ConnectionStateDecider.ERROR_FAILED_SSL_HANDSHAKE,
                                true, Uri.parse(failingUrl), "");
                    }
                }
            });
        }

        private void dispatchPipModeToWeb(boolean inPictureInPicture) {
            if (isFinishing() || isDestroyed() || webView == null) return;
            String server = savedUrl(this);
            boolean transportAllowed = !isCleartextUrl(server) || hasActiveVpnTransport(this);
            String currentUrl = webView.getUrl();
            if (!PhoneSettingsBridge.isAllowed(server, currentUrl, currentUrl, transportAllowed)) return;
            String entry = BubblePage.entryUrl(server);
            if (entry == null) return;
            webView.evaluateJavascript(
                    PhoneSettingsBridge.pipModeScript(org.json.JSONObject.quote(entry), inPictureInPicture), null);
        }

        @Override
        boolean busy() {
            return voiceRecognitionInFlight || pendingFileChooserCallback != null;
        }

        @Override
        public void onPictureInPictureModeChanged(boolean isInPictureInPictureMode, Configuration newConfig) {
            super.onPictureInPictureModeChanged(isInPictureInPictureMode, newConfig);
            dispatchPipModeToWeb(isInPictureInPictureMode);
        }

        @Override
        public void onRequestPermissionsResult(int code, String[] permissions, int[] results) {
            super.onRequestPermissionsResult(code, permissions, results);
            if (code == MicBridge.REQUEST_AUDIO_PERMISSION) handleAudioPermissionResult(permissions, results);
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
                if (pendingAudioPermissionRequest != null) {
                    denyPermissionRequestQuietly(request);
                    return;
                }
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
                return false;
            }
            Intent intent = buildVoiceRecognitionIntent(languageTag);
            try {
                voiceRecognitionInFlight = true;
                startActivityForResult(intent, MicBridge.REQUEST_VOICE_RECOGNITION);
                return true;
            } catch (ActivityNotFoundException | SecurityException failed) {
                voiceRecognitionInFlight = false;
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

        @Override void reloadPage() {
            connectionState.onLoadRequested();
            String saved = savedUrl(this);
            if (isCleartextUrl(saved) && !hasActiveVpnTransport(this)) {
                super.showVpnError(saved);
                return;
            }
            String current = webView != null ? webView.getUrl() : null;
            if (!saved.isEmpty() && current != null && ApkUpdateVerifier.isSameOrigin(saved, current)) {
                webView.reload();
            } else {
                loadSavedUrl();
            }
        }

        @Override
        protected void onActivityResult(int requestCode, int resultCode, Intent data) {
            if (requestCode == REQUEST_FILE_CHOOSER) {
                ValueCallback<Uri[]> callback = pendingFileChooserCallback;
                pendingFileChooserCallback = null;
                if (callback != null) {
                    callback.onReceiveValue(FileChooserHelper.extractUris(resultCode, data));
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
        protected void onStart() {
            super.onStart();
            if (webView != null) webView.onResume();
        }

        @Override
        protected void onStop() {
            if (webView != null) webView.onPause();
            COOKIE_WRITES.execute(CookieManager.getInstance()::flush);
            super.onStop();
        }

        @Override
        protected void onDestroy() {
            clearPendingAudioPermissionRequest();
            voiceRecognitionInFlight = false;
            if (pendingFileChooserCallback != null) {
                pendingFileChooserCallback.onReceiveValue(null);
                pendingFileChooserCallback = null;
            }
            WebViewLifecycle.destroy(webView);
            webView = null;
            super.onDestroy();
        }

        @Override
        public void onBackPressed() {
            if (errorOverlay.getVisibility() != View.VISIBLE && webView != null && webView.canGoBack()) {
                lastBackMs = -1;
                webView.goBack();
            } else {
                super.onBackPressed();
            }
        }
    }
}
