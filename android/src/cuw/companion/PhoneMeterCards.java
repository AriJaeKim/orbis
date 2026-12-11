package cuw.companion;

import android.content.Context;
import android.content.res.ColorStateList;
import android.graphics.Typeface;
import android.graphics.drawable.GradientDrawable;
import android.widget.Button;
import android.widget.LinearLayout;
import android.widget.ProgressBar;
import android.widget.TextView;

/** Passive native cards and an explicitly synthetic, manually advanced demonstration. No live adapter. */
final class PhoneMeterCards {
    private final LinearLayout rows;
    private PhoneMeterView.Snapshot snapshot;
    private boolean forest;

    private PhoneMeterCards(LinearLayout parent) {
        Context context = parent.getContext();
        parent.removeAllViews();
        TextView warning = text(context, context.getString(R.string.phone_sample_warning), 16);
        parent.addView(warning);
        Button style = button(context, context.getString(R.string.phone_style_basic));
        parent.addView(style);
        rows = new LinearLayout(context);
        rows.setOrientation(LinearLayout.VERTICAL);
        parent.addView(rows, new LinearLayout.LayoutParams(-1, -2));
        snapshot = DashboardSample.snapshot();
        style.setOnClickListener(view -> {
            forest = !forest;
            style.setText(forest ? R.string.phone_style_forest : R.string.phone_style_basic);
            paint();
        });
        addAction(parent, R.string.phone_sample_load, () -> snapshot = DashboardSample.snapshot());
        addAction(parent, R.string.phone_sample_expire,
                () -> snapshot = PhoneMeterView.recheck(snapshot, snapshot.validUntil, true));
        addAction(parent, R.string.phone_sample_disconnect,
                () -> snapshot = PhoneMeterView.recheck(snapshot, snapshot.lastCheckedAt, false));
        addAction(parent, R.string.phone_sample_rollback,
                () -> snapshot = PhoneMeterView.recheck(snapshot, snapshot.lastCheckedAt - 1, true));
        addAction(parent, R.string.phone_sample_unknown, () -> snapshot = DashboardSample.unknown());
        paint();
    }

    /** Called only under DashboardBuild.SAMPLE. No callbacks are attached to the production remote controls. */
    static void mountSamples(LinearLayout parent) {
        new PhoneMeterCards(parent);
    }

    private void addAction(LinearLayout parent, int label, Runnable action) {
        Button control = button(parent.getContext(), parent.getContext().getString(label));
        parent.addView(control);
        control.setOnClickListener(view -> {
            action.run();
            paint();
        });
    }

    private void paint() {
        // This demonstration advances its synthetic clock only on an explicit sample action.
        // Repainting or changing the palette cannot revive an invalidated snapshot.
        snapshot = PhoneMeterView.recheck(snapshot, snapshot.lastCheckedAt, true);
        render(rows, snapshot, forest);
    }

    static void render(LinearLayout target, PhoneMeterView.Snapshot snapshot, boolean forest) {
        Context context = target.getContext();
        target.removeAllViews();
        int surface = context.getColor(forest ? R.color.phone_forest_surface : R.color.phone_basic_surface);
        int ink = context.getColor(forest ? R.color.phone_forest_text : R.color.phone_basic_text);
        int muted = context.getColor(forest ? R.color.phone_forest_muted : R.color.phone_basic_muted);
        int fill = context.getColor(forest ? R.color.phone_forest_fill : R.color.phone_basic_fill);
        int track = context.getColor(forest ? R.color.phone_forest_track : R.color.phone_basic_track);
        int border = context.getColor(forest ? R.color.phone_forest_border : R.color.phone_basic_border);
        int pad = dp(context, 16);
        for (PhoneMeterView.Row row : snapshot.rows) {
            LinearLayout card = new LinearLayout(context);
            card.setOrientation(LinearLayout.VERTICAL);
            card.setPadding(pad, pad, pad, pad);
            GradientDrawable background = new GradientDrawable();
            background.setColor(surface);
            background.setCornerRadius(dp(context, 14));
            background.setStroke(dp(context, 1), border);
            card.setBackground(background);
            LinearLayout.LayoutParams layout = new LinearLayout.LayoutParams(-1, -2);
            layout.topMargin = dp(context, 12);
            target.addView(card, layout);
            TextView title = text(context, row.label, 18);
            title.setTypeface(null, Typeface.BOLD);
            title.setTextColor(ink);
            card.addView(title, new LinearLayout.LayoutParams(-1, -2));
            TextView amount = text(context, row.valueLabel(), 26);
            amount.setTextColor(ink);
            card.addView(amount, new LinearLayout.LayoutParams(-1, -2));
            boolean known = row.usagePercent != null;
            TextView state = text(context, context.getString(known ? R.string.phone_current_sample
                    : R.string.phone_unknown_sample), 16);
            state.setTextColor(muted);
            card.addView(state, new LinearLayout.LayoutParams(-1, -2));
            if (known) {
                ProgressBar bar = new ProgressBar(context, null, android.R.attr.progressBarStyleHorizontal);
                bar.setMax(10000);
                bar.setProgress((int) Math.round(row.usagePercent * 100));
                bar.setProgressTintList(ColorStateList.valueOf(fill));
                bar.setProgressBackgroundTintList(ColorStateList.valueOf(track));
                bar.setContentDescription(row.label + ": " + row.valueLabel() + " (synthetic sample)");
                LinearLayout.LayoutParams barLayout = new LinearLayout.LayoutParams(-1, dp(context, 8));
                barLayout.topMargin = dp(context, 8);
                card.addView(bar, barLayout);
            }
            TextView reset = text(context, context.getString(row.resetAt == null
                    ? R.string.phone_reset_unknown : R.string.phone_reset_sample), 14);
            reset.setTextColor(muted);
            card.addView(reset, new LinearLayout.LayoutParams(-1, -2));
        }
        TextView expiry = text(context, context.getString(snapshot.invalidated
                ? R.string.phone_expired_sample : R.string.phone_expiry_sample), 14);
        expiry.setTextColor(context.getColor(R.color.text_quiet));
        target.addView(expiry, new LinearLayout.LayoutParams(-1, -2));
    }

    private static TextView text(Context context, String value, float size) {
        TextView view = new TextView(context);
        view.setText(value);
        view.setTextSize(size);  // sp: honors Android font scaling, including accessibility sizes
        view.setTextColor(context.getColor(R.color.text));
        view.setSingleLine(false);
        return view;
    }

    private static Button button(Context context, String label) {
        Button button = new Button(context);
        button.setText(label);
        button.setAllCaps(false);
        button.setMinHeight(dp(context, 48));
        button.setLayoutParams(new LinearLayout.LayoutParams(-1, -2));
        return button;
    }

    private static int dp(Context context, int value) {
        return Math.round(value * context.getResources().getDisplayMetrics().density);
    }
}
