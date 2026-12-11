package cuw.companion;

import android.graphics.Insets;
import android.os.Build;
import android.view.View;
import android.view.WindowInsets;

/** Small view helpers shared by the two screens. */
final class Ui {
    private Ui() {
    }

    /**
     * Pads a screen's root view by the status bar, the navigation bar, a camera cutout and the keyboard. Android 15
     * draws an app targeting it edge to edge, under those bars; older versions pass zero here for the bars they fit.
     */
    static void fitSystemBars(View root) {
        final int left = root.getPaddingLeft();
        final int top = root.getPaddingTop();
        final int right = root.getPaddingRight();
        final int bottom = root.getPaddingBottom();
        root.setOnApplyWindowInsetsListener((view, insets) -> {
            int[] bars = bars(insets);
            view.setPadding(left + bars[0], top + bars[1], right + bars[2], bottom + bars[3]);
            return insets;
        });
        root.requestApplyInsets();
    }

    @SuppressWarnings("deprecation")
    private static int[] bars(WindowInsets insets) {
        if (Build.VERSION.SDK_INT >= 30) {
            Insets bars = insets.getInsets(WindowInsets.Type.systemBars() | WindowInsets.Type.displayCutout()
                    | WindowInsets.Type.ime());
            return new int[] {bars.left, bars.top, bars.right, bars.bottom};
        }
        return new int[] {insets.getSystemWindowInsetLeft(), insets.getSystemWindowInsetTop(),
            insets.getSystemWindowInsetRight(), insets.getSystemWindowInsetBottom()};
    }
}
