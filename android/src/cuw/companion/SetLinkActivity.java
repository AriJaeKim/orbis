package cuw.companion;

import android.app.Activity;
import android.content.Intent;
import android.os.Build;
import android.os.Bundle;
import android.view.View;
import android.view.WindowManager;
import android.view.inputmethod.EditorInfo;
import android.widget.Button;
import android.widget.EditText;
import android.widget.TextView;
import android.widget.Toast;

/**
 * Setting the PC's link: the owner types the PC's full Tailscale name or its 100. address, or pastes a full rdp://
 * link. It is saved only when LinkCheck accepts it; otherwise the screen shows the check's reason. The manifest
 * makes it singleTop, so a second tap brings this screen's message here instead of opening another copy. Its
 * "Open Windows App" button works with no link, as the main screen's does.
 */
public final class SetLinkActivity extends Activity {
    static final String EXTRA_MESSAGE = "cuw.companion.MESSAGE";
    private static final String STATE_MESSAGE = "message";
    private static final String STATE_PROBLEM = "problem";

    private EditText input;
    private Button windowsApp;
    private TextView message;
    /** The message on screen (a reason or a notice, never the link), kept across a rotation; null when none. */
    private String shown;
    private boolean problem;

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        getWindow().addFlags(WindowManager.LayoutParams.FLAG_SECURE);  // every API level: no screenshots or Recents
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            setRecentsScreenshotEnabled(false);  // and on 13+, no Recents snapshot either: the field shows the link
        }
        setContentView(R.layout.activity_set_link);
        Ui.fitSystemBars(findViewById(R.id.root));
        input = findViewById(R.id.input);
        message = findViewById(R.id.message);
        findViewById(R.id.save).setOnClickListener(view -> save());
        findViewById(R.id.remove).setOnClickListener(view -> remove());
        windowsApp = findViewById(R.id.open_windows_app);
        windowsApp.setOnClickListener(view -> {
            if (!MainActivity.openWindowsApp(this)) {
                showMessage(getString(R.string.no_store), true);
            }
        });
        input.setOnEditorActionListener((view, action, event) -> {
            if (action == EditorInfo.IME_ACTION_DONE) {
                save();
                return true;
            }
            return false;
        });
        if (state == null) {
            String link = LinkStore.read(this);
            if (link != null) {
                input.setText(link);
            }
            showExtra(getIntent());
        } else if (state.getString(STATE_MESSAGE) != null) {
            showMessage(state.getString(STATE_MESSAGE), state.getBoolean(STATE_PROBLEM));
        }
    }

    @Override
    protected void onResume() {
        super.onResume();
        windowsApp.setText(MainActivity.windowsAppLabel(this));
    }

    @Override
    protected void onNewIntent(Intent intent) {
        super.onNewIntent(intent);
        setIntent(intent);
        showExtra(intent);
    }

    @Override
    protected void onSaveInstanceState(Bundle state) {
        super.onSaveInstanceState(state);
        if (shown != null) {
            state.putString(STATE_MESSAGE, shown);
            state.putBoolean(STATE_PROBLEM, problem);
        }
    }

    private void save() {
        LaunchChoice.Save check = LaunchChoice.save(input.getText().toString());
        if (check.checkFailed) {
            showMessage(getString(R.string.check_failed_save), true);  // nothing saved; the field keeps its text
            return;
        }
        if (check.link == null) {
            showMessage(getString(R.string.not_saved, check.reason), true);
            return;
        }
        if (!LinkStore.save(this, check.link)) {
            showMessage(getString(R.string.save_failed), true);
            return;
        }
        Toast.makeText(this, R.string.saved, Toast.LENGTH_SHORT).show();
        finish();
    }

    private void remove() {
        if (!LinkStore.clear(this)) {
            showMessage(getString(R.string.remove_failed), true);
            return;
        }
        input.setText("");
        showMessage(getString(R.string.removed), false);
    }

    private void showExtra(Intent intent) {
        String text = intent.getStringExtra(EXTRA_MESSAGE);
        if (text != null) {
            showMessage(text, true);
        }
    }

    private void showMessage(String text, boolean isProblem) {
        shown = text;
        problem = isProblem;
        message.setText(text);
        message.setTextColor(getColor(isProblem ? R.color.problem : R.color.text));
        message.setVisibility(View.VISIBLE);
    }
}
