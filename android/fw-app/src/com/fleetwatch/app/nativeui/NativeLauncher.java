package com.fleetwatch.app.nativeui;

import android.app.Activity;
import android.app.AlertDialog;
import android.graphics.Insets;
import android.net.Uri;
import android.os.Build;
import android.text.InputType;
import android.view.View;
import android.view.WindowInsets;
import android.widget.Button;
import android.widget.EditText;
import android.widget.LinearLayout;
import android.widget.ScrollView;
import android.widget.Toast;

import com.fleetwatch.app.ApkUpdateVerifier;
import com.fleetwatch.app.OrbisPushRegistration;
import com.fleetwatch.app.R;

import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.nio.file.Path;
import java.util.List;
import java.util.concurrent.Executor;
import java.util.function.Consumer;

/** Owns one native surface per selected origin. All callbacks run on the activity thread. */
public final class NativeLauncher implements NativeShellView.Actions {
    private final Activity owner;
    private final LinearLayout content;
    private final Executor worker;
    private final Runnable hostPicker;
    private final Runnable settings;
    private final Runnable dashboard;
    private final Runnable phoneDashboard;
    private final Consumer<AlertDialog> show;
    private final OrbisCacheDb database;
    private final NativeLiveFeed feed;
    private String server;
    private NativeShellView shell;

    public NativeLauncher(Activity owner, LinearLayout content, Executor worker, Runnable hostPicker,
                          Runnable settings, Runnable dashboard, Runnable phoneDashboard, Consumer<AlertDialog> show) {
        this.owner = owner;
        this.content = content;
        this.worker = worker;
        this.hostPicker = hostPicker;
        this.settings = settings;
        this.dashboard = dashboard;
        this.phoneDashboard = phoneDashboard;
        this.show = show;
        database = new OrbisCacheDb(owner);
        feed = new NativeLiveFeed(owner.getApplicationContext(), worker, owner::runOnUiThread, database,
                this::notifyUser);
    }

    public boolean bind(String selected) {
        if (selected.equals(server)) return false;
        server = selected;
        mount(selected);
        return true;
    }

    private void mount(String selected) {
        if (shell != null) content.removeView(shell);
        String scope = NativePairing.scope(selected);
        String label = selected.isEmpty() ? "Choose host" : Uri.parse(selected).getAuthority();
        shell = new NativeShellView(owner, scope, label, this);
        content.addView(shell, new LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, 0, 1));
        feed.bind(selected, shell);
        if (!selected.isEmpty()) shell.hydrate(worker, database);
    }

    public void close() {
        feed.close();
        worker.execute(database::close);
    }
    public void showNow() { shell.showNow(); }
    public void offline() { feed.offline(); }
    public void online() { feed.online(); }

    @Override public void chooseHost() { hostPicker.run(); }
    @Override public void openFullWebDashboard() { dashboard.run(); }
    @Override public void openPhoneDashboard() { phoneDashboard.run(); }

    @Override public void chooseDistributor() {
        String[] packages = OrbisPushRegistration.distributors(owner).toArray(new String[0]);
        AlertDialog.Builder dialog = new AlertDialog.Builder(owner)
                .setTitle("UnifiedPush distributor")
                .setNegativeButton(R.string.action_cancel, null)
                .setNeutralButton("Turn off", (d, which) -> {
                    boolean done = OrbisPushRegistration.unregister(owner);
                    notifyUser(done ? "Push disabled" : "Could not fully unregister. Retry turning off push.");
                    feed.syncPush();
                });
        if (packages.length == 0) {
            dialog.setMessage("No UnifiedPush distributor found on this phone.");
        } else {
            dialog.setItems(packages, (d, which) -> {
                boolean sent = OrbisPushRegistration.register(owner, packages[which]);
                notifyUser(sent
                        ? "Push registration requested. Alerts start after the paired daemon accepts it."
                        : "Could not register with this distributor.");
                feed.syncPush();
            });
        }
        show.accept(dialog.create());
    }

    @Override public void pairPhone() {
        if (server.isEmpty()) {
            notifyUser("Choose a host first.");
            return;
        }
        EditText input = new EditText(owner);
        input.setInputType(InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_VARIATION_PASSWORD);
        input.setImportantForAutofill(View.IMPORTANT_FOR_AUTOFILL_NO);
        input.setHint("Daemon bearer token");
        AlertDialog dialog = new AlertDialog.Builder(owner)
                .setTitle("Pair this phone")
                .setMessage("Live readings and push alerts need this phone's own key for "
                        + Uri.parse(server).getAuthority() + ". The token you enter is exchanged for that key "
                        + "and is not saved. Pairing replaces any earlier host.")
                .setView(input)
                .setPositiveButton("Pair", null)
                .setNegativeButton(R.string.action_cancel, null).create();
        dialog.setOnShowListener(d -> dialog.getButton(AlertDialog.BUTTON_POSITIVE).setOnClickListener(v -> {
            byte[] token = input.getText().toString().trim().getBytes(StandardCharsets.UTF_8);
            if (!NativePairing.validToken(token)) {
                input.setError("Enter the daemon's bearer token");
                return;
            }
            input.getText().clear();
            dialog.dismiss();
            feed.pair(token, () -> {
                mount(server);
                feed.online();
            });
        }));
        show.accept(dialog);
    }

    private void notifyUser(String message) {
        Toast.makeText(owner, message, Toast.LENGTH_LONG).show();
    }

    @Override public void requestEstopConfirmation() {
        offerDashboard("Emergency stop", "Review and confirm the stop on the signed-in dashboard. "
                + "Opening it will not stop work.");
    }

    @Override public void open(NativeShellView.Destination destination) {
        if (destination == NativeShellView.Destination.SETTINGS) {
            settings.run();
            return;
        }
        String name = destination.name().toLowerCase(java.util.Locale.ROOT).replace('_', ' ');
        offerDashboard(Character.toUpperCase(name.charAt(0)) + name.substring(1),
                "Open the signed-in dashboard to view " + name + "?");
    }

    private void offerDashboard(String title, String detail) {
        show.accept(new AlertDialog.Builder(owner).setTitle(title).setMessage(detail)
                .setNegativeButton(R.string.action_cancel, null)
                .setPositiveButton("Open Full Web Dashboard", (dialog, which) -> dashboard.run()).create());
    }

    // Preferences are process-cached. Publish the validated origin independently for the private
    // dashboard. The web process owns its session and cannot supply a URL to the launcher.
    private static Path origin(Activity owner) {
        return owner.getNoBackupFilesDir().toPath().resolve("dashboard_origin");
    }

    public static boolean publish(Activity owner, String server) {
        if (!ApkUpdateVerifier.isValidServerUrl(server)) return false;
        try {
            StateBootSnapshot.replace(origin(owner), server.getBytes(StandardCharsets.UTF_8));
            return true;
        } catch (IOException unavailable) {
            return false;
        }
    }

    public static String dashboardOrigin(Activity owner) {
        try {
            byte[] data = StateBootSnapshot.readBounded(origin(owner), 1024);
            String value = new String(data, StandardCharsets.UTF_8);
            return ApkUpdateVerifier.isValidServerUrl(value) ? value : "";
        } catch (IOException unavailable) {
            return "";
        }
    }

    // API 26-29 fallback before WindowInsets.Type.systemBars() was added in API 30 (minSdk 26).
    @SuppressWarnings("deprecation")
    private static WindowInsets applyLegacySystemWindowInsets(View view, WindowInsets insets) {
        view.setPadding(insets.getSystemWindowInsetLeft(), insets.getSystemWindowInsetTop(),
                insets.getSystemWindowInsetRight(), insets.getSystemWindowInsetBottom());
        return insets.consumeSystemWindowInsets();
    }

    public static void insets(View root) {
        root.setOnApplyWindowInsetsListener((view, insets) -> {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                Insets bars = insets.getInsets(WindowInsets.Type.systemBars()
                        | WindowInsets.Type.displayCutout() | WindowInsets.Type.ime());
                view.setPadding(bars.left, bars.top, bars.right, bars.bottom);
                return WindowInsets.CONSUMED;
            }
            return applyLegacySystemWindowInsets(view, insets);
        });
    }

    public static AlertDialog picker(Activity owner, String version, String current, List<String> recent,
                                     Consumer<String> save) {
        ScrollView scroll = new ScrollView(owner);
        LinearLayout choices = new LinearLayout(owner);
        choices.setOrientation(LinearLayout.VERTICAL);
        scroll.addView(choices);
        EditText input = new EditText(owner);
        input.setInputType(InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_VARIATION_URI);
        input.setHint(R.string.settings_hint);
        input.setText(current);
        choices.addView(input);
        AlertDialog dialog = new AlertDialog.Builder(owner)
                .setTitle("Orbis v" + version + " — Server URL").setView(scroll)
                .setPositiveButton(R.string.action_save, null)
                .setNegativeButton(R.string.action_cancel, null).create();
        for (String url : recent) {
            Button choice = new Button(owner);
            choice.setAllCaps(false);
            choice.setText(url);
            choice.setOnClickListener(v -> {
                dialog.dismiss();
                save.accept(url);
            });
            choices.addView(choice);
        }
        dialog.setOnShowListener(d -> dialog.getButton(AlertDialog.BUTTON_POSITIVE).setOnClickListener(v -> {
            String candidate = input.getText().toString().trim();
            if (!ApkUpdateVerifier.isValidServerUrl(candidate)) {
                input.setError("Enter a valid https:// or Tailscale IP Orbis URL");
                return;
            }
            dialog.dismiss();
            save.accept(candidate);
        }));
        return dialog;
    }
}
