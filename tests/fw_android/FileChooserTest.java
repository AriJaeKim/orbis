import java.util.ArrayList;
import java.util.List;

/** Run the dashboard's chooser callback and the full picker fallback chain without an Android SDK. */
public final class FileChooserTest {
    public static void main(String[] args) {
        MainActivity activity = new MainActivity();
        List<Uri[]> results = new ArrayList<>();
        ValueCallback<Uri[]> callback = results::add;
        boolean handled = activity.client.onShowFileChooser(null, callback, new WebChromeClient.FileChooserParams());
        // WebView owns cancellation only when the override declines the request.
        if (!handled) callback.onReceiveValue(null);
        if (!activity.attempts.equals(List.of("android.provider.action.PICK_IMAGES", "pick", "open"))) {
            throw new AssertionError("Unexpected picker attempts: " + activity.attempts);
        }
        if (results.size() != 1 || results.get(0) != null) {
            throw new AssertionError("Expected one cancellation, received " + results.size());
        }
        if (!handled || activity.pendingFileChooserCallback != null) {
            throw new AssertionError("Cancellation must consume the request and release the callback");
        }
    }
}

class MainActivity extends Activity {
    static final int REQUEST_FILE_CHOOSER = 1;
    ValueCallback<Uri[]> pendingFileChooserCallback;
    final WebChromeClient client = new WebChromeClient() {
        // WEBVIEW_OVERRIDE
    };
}

class Activity {
    static final int RESULT_OK = -1;
    final List<String> attempts = new ArrayList<>();

    void startActivityForResult(Intent intent, int code) {
        attempts.add(intent.action);
        throw new SecurityException("Blocked by policy");
    }
}

abstract class WebChromeClient {
    static class FileChooserParams {
        static final int MODE_OPEN_MULTIPLE = 1;
        int getMode() { return MODE_OPEN_MULTIPLE; }
        String[] getAcceptTypes() { return new String[] {"image/png"}; }
    }

    public boolean onShowFileChooser(WebView web, ValueCallback<Uri[]> callback, FileChooserParams params) {
        return false;
    }
}

interface ValueCallback<T> { void onReceiveValue(T value); }
class WebView {}
class Uri {}
class ActivityNotFoundException extends RuntimeException {}

class Intent {
    static final String ACTION_PICK = "pick", ACTION_OPEN_DOCUMENT = "open";
    static final String CATEGORY_OPENABLE = "openable", EXTRA_ALLOW_MULTIPLE = "multiple";
    final String action;
    Intent(String action, Uri... data) { this.action = action; }
    void setType(String type) {}
    void putExtra(String key, Object value) {}
    void addCategory(String category) {}
    Uri getData() { return null; }
    ClipData getClipData() { return null; }
}

interface ClipData {
    int getItemCount();
    Item getItemAt(int index);
    interface Item { Uri getUri(); }
}

class MediaStore {
    static class Images {
        static class Media { static final Uri EXTERNAL_CONTENT_URI = new Uri(); }
    }
}

class Toast {
    static final int LENGTH_SHORT = 0;
    static Toast makeText(Activity owner, String text, int duration) { return new Toast(); }
    void show() {}
}
