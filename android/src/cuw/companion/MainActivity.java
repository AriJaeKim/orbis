package cuw.companion;

import android.app.Activity;
import android.content.ActivityNotFoundException;
import android.content.Intent;
import android.net.Uri;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.view.View;
import android.view.WindowManager;
import android.widget.Button;
import android.widget.TextView;
import android.widget.LinearLayout;
import java.lang.ref.WeakReference;

/**
 * The one screen: a large "Remote into desktop" button that opens Windows App with the PC's link (docs/REMOTE.md).
 * It never shows anything about the PC's state, and the button is never turned off. The link goes to Windows App
 * and no other app. When Windows App does not take an rdp:// link, it says to open Windows App and tap the PC, with
 * a button that does the first half; after a hand-off it says the same as an "if", because Windows App may take the
 * link and still not open the PC. After the first hand-off it asks once whether Windows App opened the PC; after a
 * No the button opens Windows App itself (LaunchChoice). At launch it runs the link check's self-test (SelfTest) in
 * the background; a failure shows a note, and the button keeps working.
 */
public final class MainActivity extends Activity {
    static final String WINDOWS_APP = "com.microsoft.rdc.androidx";
    private static final String STORE_APP = "market://details?id=" + WINDOWS_APP;
    private static final String STORE_WEB = "https://play.google.com/store/apps/details?id=" + WINDOWS_APP;
    private static final String STATE_FALLBACK = "fallback";
    private static final String STATE_ASKING = "asking";
    /**
     * What the fallback shows: nothing; the hint, as no Windows App took the link; the hint after a hand-off; the
     * hint after the owner said No, as the button now opens Windows App itself.
     */
    private static final int HIDDEN = 0;
    private static final int NO_APP = 1;
    private static final int HANDED_OFF = 2;
    private static final int TAP_PC = 3;

    /** This process's self-test result, null until it has run; set once by the test's thread. */
    private static volatile SelfTest selfTest;
    /** Main thread only: whether the self-test has started, and the screen in front to show its result on. */
    private static boolean selfTestStarted;
    private static WeakReference<MainActivity> inFront = new WeakReference<>(null);

    private View fallback;
    private TextView fallbackText;
    private Button windowsApp;
    private TextView note;
    private TextView selfTestNote;
    private View ask;
    private int fallbackKind = HIDDEN;
    /**
     * The hand-off question is on screen, kept across a rotation. It goes with a Yes or No, or with the next tap: only
     * a tap that hands the link off asks it again, so a No never answers a tap that did not reach Windows App.
     */
    private boolean asking;

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        getWindow().addFlags(WindowManager.LayoutParams.FLAG_SECURE);  // every API level: no screenshots or Recents
        setContentView(R.layout.activity_main);
        if (DashboardBuild.SAMPLE) {
            findViewById(R.id.usage_example_heading).setVisibility(View.VISIBLE);
            findViewById(R.id.usage_sample_cards).setVisibility(View.VISIBLE);
            renderUsageExamples();
        }
        Ui.fitSystemBars(findViewById(R.id.root));
        fallback = findViewById(R.id.fallback);
        fallbackText = findViewById(R.id.fallback_text);
        windowsApp = findViewById(R.id.open_windows_app);
        note = findViewById(R.id.note);
        selfTestNote = findViewById(R.id.self_test);
        ask = findViewById(R.id.ask);
        TextView about = findViewById(R.id.about);
        about.setText(getString(R.string.about, LinkCheck.RULES));
        findViewById(R.id.remote).setOnClickListener(view -> remote());
        findViewById(R.id.change_link).setOnClickListener(view -> openSetLink(null));
        windowsApp.setOnClickListener(view -> windowsAppOrNote());
        findViewById(R.id.ask_yes).setOnClickListener(view -> answer(LaunchChoice.OPENED));
        findViewById(R.id.ask_no).setOnClickListener(view -> answer(LaunchChoice.NOT_OPENED));
        if (state != null) {
            fallbackKind = state.getInt(STATE_FALLBACK, HIDDEN);  // shown by onResume
            asking = state.getBoolean(STATE_ASKING, false);
        }
        startSelfTest();
    }

    /** Show fixed examples only; no account or PC data is read. */
    private void renderUsageExamples() {
        LinearLayout cards = findViewById(R.id.usage_sample_cards);
        PhoneMeterCards.mountSamples(cards);
    }

    @Override
    protected void onResume() {
        super.onResume();
        inFront = new WeakReference<>(this);
        boolean answeredNo = LinkStore.readChoice(this) == LaunchChoice.NOT_OPENED;
        if (!answeredNo && LinkStore.read(this) == null) {
            showNote(getString(R.string.need_link));  // after a No the button needs no link
        } else {
            note.setVisibility(View.GONE);
        }
        showFallback(fallbackKind);  // again, so the button's label follows Windows App being installed meanwhile
        ask.setVisibility(asking ? View.VISIBLE : View.GONE);
        showSelfTest();  // on every resume, so a failure note stays for as long as the app runs
    }

    @Override
    protected void onPause() {
        super.onPause();
        if (inFront.get() == this) {
            inFront = new WeakReference<>(null);
        }
    }

    @Override
    protected void onSaveInstanceState(Bundle state) {
        super.onSaveInstanceState(state);
        state.putInt(STATE_FALLBACK, fallbackKind);
        state.putBoolean(STATE_ASKING, asking);
    }

    /**
     * The button: after a No, Windows App itself; else check the saved link again (fail closed) and hand it off. A
     * check that cannot run on this phone sends nothing and offers the Windows App button, which needs no link.
     */
    private void remote() {
        showFallback(HIDDEN);
        asking = false;  // every outcome but a hand-off leaves the question off; the hand-off below asks again
        ask.setVisibility(View.GONE);
        int answer = LinkStore.readChoice(this);
        String link = answer == LaunchChoice.NOT_OPENED ? null : LinkStore.read(this);
        LaunchChoice.Tap tap = LaunchChoice.tap(answer, link);
        if (tap.action == LaunchChoice.WINDOWS_APP) {
            showFallback(TAP_PC);  // seen on coming back: Windows App opens on its list of PCs
            windowsAppOrNote();
            return;
        }
        if (tap.action == LaunchChoice.SET_LINK) {
            openSetLink(getString(R.string.need_link));
            return;
        }
        if (tap.action == LaunchChoice.CHECK_FAILED) {
            showNote(getString(R.string.check_failed_tap));  // the link stays here; Windows App's button still works
            showFallback(TAP_PC);
            return;
        }
        if (tap.action != LaunchChoice.HAND_OFF) {
            openSetLink(getString(R.string.saved_link_refused, tap.reason));
            return;
        }
        Intent view = new Intent(Intent.ACTION_VIEW, Uri.parse(tap.uri));
        view.setPackage(WINDOWS_APP);  // only Windows App ever gets the link, with no chooser and no other app
        if (view.resolveActivity(getPackageManager()) != null && start(this, view)) {
            showFallback(HANDED_OFF);  // seen on coming back, in case Windows App took the link but did not use it
            asking = LaunchChoice.ask(answer, true);
            ask.setVisibility(asking ? View.VISIBLE : View.GONE);
        } else {
            showFallback(NO_APP);
        }
    }

    /** The owner's Yes or No, saved for good. A No turns the hint into "tap the PC", as the next tap will need. */
    private void answer(int choice) {
        if (!LinkStore.saveChoice(this, choice)) {
            showNote(getString(R.string.answer_save_failed));
            return;
        }
        asking = false;
        ask.setVisibility(View.GONE);
        if (choice == LaunchChoice.NOT_OPENED) {
            showFallback(TAP_PC);
            note.setVisibility(View.GONE);
        }
    }

    private void showFallback(int kind) {
        if (kind != NO_APP && kind != HANDED_OFF && kind != TAP_PC) {
            fallbackKind = HIDDEN;
            fallback.setVisibility(View.GONE);
            return;
        }
        fallbackKind = kind;
        fallbackText.setText(kind == HANDED_OFF ? R.string.fallback_handed_off : R.string.fallback);
        windowsApp.setText(windowsAppLabel(this));
        fallback.setVisibility(View.VISIBLE);
    }

    private void windowsAppOrNote() {
        if (!openWindowsApp(this)) {
            showNote(getString(R.string.no_store));
        }
    }

    /** Runs once per process, off the main thread, so a slow phone never holds the button back. */
    private static void startSelfTest() {
        if (selfTestStarted) {
            return;
        }
        selfTestStarted = true;
        Handler main = new Handler(Looper.getMainLooper());
        Thread thread = new Thread(() -> {
            // Anything thrown out of a thread ends the whole app on Android, so the self-test can only ever cost
            // the note, never the button.
            try {
                selfTest = SelfTest.run(LinkFixtures.CASES, LinkFixtures.RULES);
            } catch (Throwable t) {
                selfTest = SelfTest.crashed();
            }
            main.post(() -> {
                MainActivity front = inFront.get();
                if (front != null) {
                    front.showSelfTest();
                }
            });
        }, "fw-self-test");
        thread.setDaemon(true);
        thread.setPriority(Thread.MIN_PRIORITY);
        thread.start();
    }

    /** The self-test's note: shown only after a failure. It never touches the button. */
    private void showSelfTest() {
        SelfTest result = selfTest;
        if (result == null || result.passed()) {
            selfTestNote.setVisibility(View.GONE);
            return;
        }
        selfTestNote.setText(getString(R.string.self_test_failed, result.problems(), result.checks()));
        selfTestNote.setVisibility(View.VISIBLE);
    }

    /** "Open Windows App" when it is installed, else "Get Windows App". */
    static int windowsAppLabel(Activity activity) {
        boolean installed = activity.getPackageManager().getLaunchIntentForPackage(WINDOWS_APP) != null;
        return installed ? R.string.open_windows_app : R.string.get_windows_app;
    }

    /**
     * Windows App's own launch screen when it is installed, else its Google Play page (the store app, then web).
     * No link or URI goes with it. SetLinkActivity's button uses it too. False when nothing could open.
     */
    static boolean openWindowsApp(Activity activity) {
        Intent launch = activity.getPackageManager().getLaunchIntentForPackage(WINDOWS_APP);
        if (launch != null && start(activity, launch)) {
            return true;
        }
        return start(activity, new Intent(Intent.ACTION_VIEW, Uri.parse(STORE_APP)))
                || start(activity, new Intent(Intent.ACTION_VIEW, Uri.parse(STORE_WEB)));
    }

    private static boolean start(Activity activity, Intent intent) {
        try {
            activity.startActivity(intent);
            return true;
        } catch (ActivityNotFoundException | SecurityException e) {
            return false;
        }
    }

    /** Opens the set-link screen with a message (never the link itself), or none. */
    private void openSetLink(String message) {
        Intent intent = new Intent(this, SetLinkActivity.class);
        if (message != null) {
            intent.putExtra(SetLinkActivity.EXTRA_MESSAGE, message);
        }
        startActivity(intent);
    }

    private void showNote(String text) {
        note.setText(text);
        note.setVisibility(View.VISIBLE);
    }
}
