package com.fleetwatch.app.nativeui;

import android.content.Context;
import android.database.sqlite.SQLiteException;
import android.graphics.Color;
import android.graphics.drawable.GradientDrawable;
import android.graphics.drawable.InsetDrawable;
import android.text.TextUtils;
import android.view.Gravity;
import android.view.View;
import android.widget.Button;
import android.widget.LinearLayout;
import android.widget.ScrollView;
import android.widget.TextView;

import com.fleetwatch.app.nativeui.StateBootSnapshot.Surface;

import java.nio.file.Path;
import java.util.EnumMap;
import java.util.EnumSet;
import java.util.Map;
import java.util.concurrent.Executor;

import static android.view.ViewGroup.LayoutParams.MATCH_PARENT;
import static android.view.ViewGroup.LayoutParams.WRAP_CONTENT;

/** One view per host/account. Replace on scope change. All public updates run on the UI thread. */
public final class NativeShellView extends LinearLayout {
    public enum Destination {
        APPROVALS, CRITICAL_ALERTS, THREADS, SUBAGENTS, TASKS, SCHEDULES, USAGE, FLEET, SETTINGS, GRANTS
    }

    /** Navigation only. The owner checks live scope, step-up and authorization before any write. */
    public interface Actions {
        void chooseHost();
        void requestEstopConfirmation();
        void open(Destination destination);
        void openFullWebDashboard();
        void openPhoneDashboard();
        void chooseDistributor();
        void pairPhone();
    }

    private static final int BACKGROUND = Color.parseColor("#080A0E");
    private static final int PANEL = Color.parseColor("#12151A");
    private static final int RULE = Color.parseColor("#1E2228");
    private static final int ACCENT = Color.parseColor("#7DC9FC");
    private static final int TEXT = Color.parseColor("#E6EDF3");
    private static final int ALERT = Color.parseColor("#FF969B");
    private static final int TARGET_DP = 48;
    private static final int HOST_DP = 40;
    private static final String[] LABELS = {"Now", "Chat", "Work", "System"};

    private final String scope;
    private final Actions actions;
    private final TextView status;
    private final TextView summary;
    private final Button approvals;
    private final LinearLayout content;
    private final ScrollView scroll;
    private final EnumMap<Surface, Button> tabs = new EnumMap<>(Surface.class);
    private final EnumMap<Surface, StateBootSnapshot> cache = new EnumMap<>(Surface.class);
    private final EnumSet<Surface> live = EnumSet.noneOf(Surface.class);
    private Surface current = Surface.NOW;
    private int pending = StateBootSnapshot.UNKNOWN;
    private boolean reachable;
    private boolean offline;
    private boolean stopped;
    private String lastSummary;
    private String lastApprovals;
    private String lastStatus;
    private int lastStatusColor = TEXT;

    public NativeShellView(Context context, String scope, String hostLabel, Actions actions) {
        super(context);
        this.scope = StateBootSnapshot.requireScope(scope);
        this.actions = actions;
        setOrientation(VERTICAL);
        setBackgroundColor(BACKGROUND);
        LinearLayout top = row();
        Button host = button(hostLabel, v -> actions.chooseHost());
        host.setContentDescription("Choose host, " + hostLabel);
        GradientDrawable pill = new GradientDrawable();
        pill.setColor(RULE);
        pill.setCornerRadius(dp(HOST_DP / 2));
        int inset = dp((TARGET_DP - HOST_DP) / 2);
        host.setBackground(new InsetDrawable(pill, 0, inset, 0, inset));
        top.addView(host, weighted());
        Button estop = button("ESTOP", v -> actions.requestEstopConfirmation());
        estop.setTextColor(ALERT);
        top.addView(estop, WRAP_CONTENT, dp(TARGET_DP));
        addView(top, MATCH_PARENT, WRAP_CONTENT);

        status = label(14);
        status.setAccessibilityLiveRegion(View.ACCESSIBILITY_LIVE_REGION_POLITE);
        status.setBackgroundColor(PANEL);
        addView(status, MATCH_PARENT, WRAP_CONTENT);
        scroll = new ScrollView(context);
        content = new LinearLayout(context);
        content.setOrientation(VERTICAL);
        scroll.addView(content, MATCH_PARENT, WRAP_CONTENT);
        addView(scroll, new LayoutParams(MATCH_PARENT, 0, 1f));
        approvals = button("Pending approvals", v -> actions.open(Destination.APPROVALS));
        approvals.setGravity(Gravity.START | Gravity.CENTER_VERTICAL);
        summary = label(16);

        LinearLayout bottom = row();
        for (Surface surface : Surface.values()) {
            Button tab = button(LABELS[surface.ordinal()], v -> select(surface));
            tabs.put(surface, tab);
            bottom.addView(tab, weighted());
        }
        addView(bottom, MATCH_PARENT, WRAP_CONTENT);
        select(Surface.NOW);
    }

    /** Submit to a background executor. Publish the small boot file before opening SQLite. */
    public void hydrate(Executor worker, OrbisCacheDb database) {
        Path directory = getContext().getNoBackupFilesDir().toPath();
        worker.execute(() -> {
            StateBootSnapshot boot = StateBootSnapshot.read(directory, scope);
            if (boot != null) post(() -> cached(Surface.NOW, boot));
            try {
                Map<Surface, StateBootSnapshot> rows = database.read(scope);
                if (!rows.isEmpty()) post(() -> applyCachedBatch(rows));
            } catch (SQLiteException unavailable) {
                // Boot and live data remain usable if the optional projection cache fails.
            }
        });
    }

    private boolean storeCached(Surface surface, StateBootSnapshot value) {
        if (surface == null || value == null) return false;
        StateBootSnapshot previous = cache.get(surface);
        if (!scope.equals(value.scope) || live.contains(surface)
                || (previous != null && previous.observedAtMs >= value.observedAtMs)) return false;
        cache.put(surface, value);
        return surface == current;
    }

    private void cached(Surface surface, StateBootSnapshot value) {
        if (storeCached(surface, value)) render();
    }

    private void applyCachedBatch(Map<Surface, StateBootSnapshot> rows) {
        boolean visibleChanged = false;
        for (Map.Entry<Surface, StateBootSnapshot> entry : rows.entrySet()) {
            if (storeCached(entry.getKey(), entry.getValue())) visibleChanged = true;
        }
        if (visibleChanged) render();
    }

    /** Supply only validated daemon data. No cached type can signal live connectivity. */
    public void validated(String sourceScope, Surface surface, long observedAtMs, String text, int pendingCount,
                          boolean estopActive) {
        if (!scope.equals(sourceScope)) return;
        cache.put(surface, new StateBootSnapshot(scope, observedAtMs, pendingCount, text));
        live.add(surface);
        offline = false;
        stopped = estopActive;
        pending = pendingCount;
        render();
    }

    public void showNow() {
        select(Surface.NOW);
    }

    /** Liveness never authenticates a session or promotes a cached projection to live. */
    public void hostReachable() {
        offline = false;
        reachable = true;
        render();
    }

    public void disconnected() {
        reachable = false;
        offline = true;
        unverified();
    }

    /** The host may answer, but there is no accepted session or its readings failed. */
    public void unverified() {
        live.clear();
        pending = StateBootSnapshot.UNKNOWN;
        render();
    }

    private void render() {
        StateBootSnapshot saved = cache.get(current);
        boolean fresh = live.contains(current);
        String message = saved == null ? null : saved.summary;
        String nextSummary = TextUtils.isEmpty(message) ? "No readings available" : message;
        if (!nextSummary.equals(lastSummary)) {
            lastSummary = nextSummary;
            summary.setText(nextSummary);
        }
        int count = fresh ? pending : saved == null ? StateBootSnapshot.UNKNOWN : saved.pendingApprovals;
        String nextApprovals = "Pending approvals · " + (count < 0 ? "Unknown"
                // A device key cannot read approvals that wait in T3.
                : count + " (T3 not included)");
        if (!nextApprovals.equals(lastApprovals)) {
            lastApprovals = nextApprovals;
            approvals.setText(nextApprovals);
        }
        String state = fresh ? "Live" : saved != null ? "Stale · cached"
                : offline ? "No recent data" : reachable ? "Host online · No live readings" : "Waiting for live data";
        if (offline) state = "Offline · " + state;
        if (stopped) state = (live.isEmpty() ? "Last known ESTOP" : "ESTOP active") + " · " + state;
        int nextStatusColor = stopped ? ALERT : ACCENT;
        if (nextStatusColor != lastStatusColor) {
            lastStatusColor = nextStatusColor;
            status.setTextColor(nextStatusColor);
        }
        if (!state.equals(lastStatus)) {
            lastStatus = state;
            status.setText(state);
        }
    }

    private void select(Surface surface) {
        current = surface;
        tabs.forEach((key, tab) -> {
            tab.setSelected(key == current);
            tab.setTextColor(key == current ? ACCENT : TEXT);
            tab.setBackgroundColor(key == current ? RULE : PANEL);
        });
        content.removeAllViews();
        if (current == Surface.NOW) content.addView(approvals, MATCH_PARENT, WRAP_CONTENT);
        content.addView(summary, MATCH_PARENT, WRAP_CONTENT);
        switch (current) {
            case CHAT:
                link("Threads", Destination.THREADS);
                link("Subagents", Destination.SUBAGENTS);
                break;
            case WORK:
                link("Tasks", Destination.TASKS);
                link("Schedules", Destination.SCHEDULES);
                break;
            case SYSTEM:
                link("Usage", Destination.USAGE);
                link("Fleet", Destination.FLEET);
                link("Settings", Destination.SETTINGS);
                addAction("Pair this phone", v -> actions.pairPhone());
                addAction("UnifiedPush distributor", v -> actions.chooseDistributor());
                link("Grants", Destination.GRANTS);
                addAction("Open Full Web Dashboard", v -> actions.openFullWebDashboard());
                addAction("Open dashboard with phone controls", v -> actions.openPhoneDashboard());
                break;
            case NOW:
                link("Critical alerts", Destination.CRITICAL_ALERTS);
                break;
        }
        scroll.scrollTo(0, 0);
        render();
    }

    private void link(String label, Destination destination) {
        addAction(label, v -> actions.open(destination));
    }

    private void addAction(String label, OnClickListener listener) {
        View divider = new View(getContext());
        divider.setBackgroundColor(RULE);
        content.addView(divider, MATCH_PARENT, 1);
        Button action = button(label, listener);
        action.setGravity(Gravity.START | Gravity.CENTER_VERTICAL);
        content.addView(action, MATCH_PARENT, WRAP_CONTENT);
    }

    private TextView label(int sp) {
        TextView text = new TextView(getContext());
        text.setTextSize(sp);
        text.setTextColor(TEXT);
        text.setPadding(dp(16), dp(10), dp(16), dp(10));
        return text;
    }

    private Button button(String title, OnClickListener listener) {
        Button button = new Button(getContext());
        button.setAllCaps(false);
        button.setText(title);
        button.setTextSize(14);
        button.setSingleLine(true);
        button.setEllipsize(TextUtils.TruncateAt.END);
        button.setMinWidth(dp(TARGET_DP));
        button.setMinHeight(dp(TARGET_DP));
        button.setPadding(dp(8), 0, dp(8), 0);
        button.setTextColor(ACCENT);
        button.setBackgroundColor(PANEL);
        button.setOnClickListener(listener);
        return button;
    }

    private LinearLayout row() {
        LinearLayout layout = new LinearLayout(getContext());
        layout.setOrientation(HORIZONTAL);
        layout.setBackgroundColor(PANEL);
        return layout;
    }

    private LayoutParams weighted() {
        return new LayoutParams(0, dp(TARGET_DP), 1f);
    }

    private int dp(int value) {
        return Math.round(value * getResources().getDisplayMetrics().density);
    }
}
