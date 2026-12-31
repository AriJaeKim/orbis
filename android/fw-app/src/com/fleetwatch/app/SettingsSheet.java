package com.fleetwatch.app;

import android.app.AlertDialog;
import android.graphics.Color;
import android.os.Build;
import android.view.Gravity;
import android.view.View;
import android.widget.Button;
import android.widget.LinearLayout;
import android.widget.ScrollView;
import android.widget.TextView;

/** Scrollable native settings rows. Each button owns its callback, even when groups are omitted. */
final class SettingsSheet {
    private static final int INSET_DP = 24;
    private static final int HEADER_PADDING_DP = 12;
    private static final int ROW_HEIGHT_DP = 48;
    private static final int HEADER_SP = 14;
    private static final int ROW_SP = 16;
    private final MainActivity activity;
    private final LinearLayout rows;
    private final AlertDialog dialog;

    SettingsSheet(MainActivity activity, String title, Runnable back) {
        this.activity = activity;
        rows = new LinearLayout(activity);
        rows.setOrientation(LinearLayout.VERTICAL);
        rows.setBackgroundColor(activity.getColor(R.color.orbis_surface));
        ScrollView scroll = new ScrollView(activity);
        scroll.addView(rows);
        AlertDialog.Builder builder = new AlertDialog.Builder(activity).setTitle(title).setView(scroll);
        if (back == null) {
            builder.setNegativeButton(R.string.action_cancel, null);
        } else {
            builder.setNegativeButton("Back", (d, which) -> back.run());
            builder.setOnCancelListener(d -> back.run());
        }
        dialog = builder.create();
    }

    void divider() {
        View line = new View(activity);
        line.setBackgroundColor(activity.getColor(R.color.orbis_border));
        rows.addView(line, LinearLayout.LayoutParams.MATCH_PARENT, activity.dp(1));
    }

    void heading(String title) {
        TextView label = new TextView(activity);
        label.setText(title);
        label.setTextSize(HEADER_SP);
        label.setTextColor(activity.getColor(R.color.orbis_accent));
        int inset = activity.dp(INSET_DP);
        label.setPaddingRelative(inset, activity.dp(HEADER_PADDING_DP), inset, 0);
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) label.setAccessibilityHeading(true);
        rows.addView(label);
    }

    void action(String title, Runnable callback) {
        Button button = new Button(activity, null, android.R.attr.borderlessButtonStyle);
        button.setAllCaps(false);
        button.setText(title);
        button.setTextSize(ROW_SP);
        button.setGravity(Gravity.START | Gravity.CENTER_VERTICAL);
        button.setMinHeight(activity.dp(ROW_HEIGHT_DP));
        int inset = activity.dp(INSET_DP);
        button.setPaddingRelative(inset, 0, inset, 0);
        button.setEnabled(callback != null);
        if (callback != null) {
            button.setTextColor(Color.WHITE);
            button.setOnClickListener(v -> {
                dialog.dismiss();
                callback.run();
            });
        }
        rows.addView(button);
    }

    AlertDialog dialog() {
        return dialog;
    }
}
