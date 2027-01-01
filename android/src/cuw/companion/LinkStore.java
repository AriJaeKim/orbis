package cuw.companion;

import android.content.Context;
import android.content.SharedPreferences;
import java.util.concurrent.ExecutionException;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;

/**
 * Where the PC's link lives: one private preferences file on this phone (cuw_link.xml), which the manifest's backup
 * and data extraction rules keep out of cloud backups and device transfers. Nothing here logs, shares or sends it.
 * The same file keeps the answer to the one-time hand-off question (LaunchChoice). Only MainActivity and
 * SetLinkActivity use this class.
 */
final class LinkStore {
    /**
     * The preferences file name; res/xml/backup_rules.xml and data_extraction_rules.xml exclude FILE + ".xml".
     * A compatibility identifier: renaming it would orphan the link saved by every installed copy.
     */
    static final String FILE = "cuw_link";
    private static final String KEY = "rdp_link";
    private static final String CHOICE = "handoff_answer";
    private static final ExecutorService COMMIT_EXECUTOR = Executors.newSingleThreadExecutor(task -> {
        Thread worker = new Thread(task, "cuw-link-store");
        worker.setDaemon(true);
        return worker;
    });

    private LinkStore() {
    }

    private static boolean commitOffMainThread(SharedPreferences.Editor editor) {
        try {
            return COMMIT_EXECUTOR.submit(editor::commit).get();
        } catch (InterruptedException interrupted) {
            Thread.currentThread().interrupt();
            return false;
        } catch (ExecutionException failed) {
            return false;
        }
    }

    /** The saved link, or null when none is set. */
    static String read(Context context) {
        String link = prefs(context).getString(KEY, null);
        return link == null || link.isEmpty() ? null : link;
    }

    /** Saves a link that already passed LinkCheck.checkForApp; false when it could not be written. */
    static boolean save(Context context, String link) {
        return commitOffMainThread(prefs(context).edit().putString(KEY, link));
    }

    static boolean clear(Context context) {
        return commitOffMainThread(prefs(context).edit().remove(KEY));
    }

    /** The answer to "Did Windows App open your PC?" (a LaunchChoice constant). Removing the link keeps it. */
    static int readChoice(Context context) {
        return LaunchChoice.parse(prefs(context).getString(CHOICE, null));
    }

    /** Saves a Yes or No for good; false when it could not be written. */
    static boolean saveChoice(Context context, int answer) {
        String stored = LaunchChoice.store(answer);
        return stored != null && commitOffMainThread(prefs(context).edit().putString(CHOICE, stored));
    }

    private static SharedPreferences prefs(Context context) {
        return context.getSharedPreferences(FILE, Context.MODE_PRIVATE);
    }
}
