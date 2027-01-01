"""Small Android SDK doubles for running the native home screen on a JVM."""

VIEW_DOUBLES = {
    "android.os.Looper": """
        public class Looper {
            static final Looper MAIN = new Looper();
            public static Looper getMainLooper() { return MAIN; }
            public static Looper myLooper() {
                return Thread.currentThread().getName().equals("main") ? MAIN : null;
            }
        }""",
    "android.graphics.Color": "public class Color { public static int parseColor(String s) { return s.hashCode(); } }",
    "android.graphics.drawable.GradientDrawable": """
        public class GradientDrawable { public void setColor(int c) {} public void setCornerRadius(float r) {} }""",
    "android.graphics.drawable.InsetDrawable": """
        public class InsetDrawable { public InsetDrawable(GradientDrawable d, int l, int t, int r, int b) {} }""",
    "android.text.TextUtils": """
        public class TextUtils {
            public enum TruncateAt { END }
            public static boolean isEmpty(CharSequence s) { return s == null || s.length() == 0; }
        }""",
    "android.view.Gravity": "public class Gravity { public static final int START=1, CENTER_VERTICAL=2; }",
    "android.view.View": """
        public class View {
            public interface OnClickListener { void onClick(View v); }
            public static final int ACCESSIBILITY_LIVE_REGION_POLITE = 1;
            public static final Queue<Runnable> UI = new java.util.concurrent.ConcurrentLinkedQueue<>();
            public static class Metrics { public float density = 1; }
            public static class Resources { public Metrics getDisplayMetrics() { return new Metrics(); } }
            final Context context;
            OnClickListener listener;
            public View(Context c) { context=c; }
            public Context getContext() { return context; }
            public Resources getResources() { return new Resources(); }
            public boolean post(Runnable r) { return UI.add(r); }
            public void setBackgroundColor(int c) {}
            public void setBackground(Object d) {}
            public void setContentDescription(CharSequence s) {}
            public void setAccessibilityLiveRegion(int n) {}
            public void setPadding(int l, int t, int r, int b) {}
            public void setSelected(boolean b) {}
            public void scrollTo(int x, int y) {}
            public void setOnClickListener(OnClickListener l) { listener=l; }
            public void performClick() { listener.onClick(this); }
        }""",
    "android.view.ViewGroup": """
        public class ViewGroup extends View {
            public static class LayoutParams { public static final int MATCH_PARENT=-1, WRAP_CONTENT=-2; }
            public final List<View> children = new ArrayList<>();
            public ViewGroup(Context c) { super(c); }
            public void addView(View v, int w, int h) { children.add(v); }
            public void addView(View v, LayoutParams p) { children.add(v); }
            public void removeAllViews() { children.clear(); }
        }""",
    "android.widget.LinearLayout": """
        public class LinearLayout extends android.view.ViewGroup {
            public static final int HORIZONTAL=0, VERTICAL=1;
            public static class LayoutParams extends android.view.ViewGroup.LayoutParams {
                public LayoutParams(int w, int h, float weight) {}
            }
            public LinearLayout(Context c) { super(c); }
            public void setOrientation(int o) {}
        }""",
    "android.widget.ScrollView": """
        public class ScrollView extends android.view.ViewGroup { public ScrollView(Context c) { super(c); } }""",
    "android.widget.TextView": """
        public class TextView extends android.view.View {
            public String text = "";
            public TextView(Context c) { super(c); }
            public void setText(CharSequence s) { text=s.toString(); }
            public void setTextSize(float f) {}
            public void setTextColor(int c) {}
            public void setGravity(int g) {}
            public void setSingleLine(boolean b) {}
            public void setEllipsize(android.text.TextUtils.TruncateAt t) {}
            public void setMinWidth(int n) {}
            public void setMinHeight(int n) {}
        }""",
    "android.widget.Button": """
        public class Button extends TextView {
            public Button(Context c) { super(c); }
            public void setAllCaps(boolean b) {}
        }""",
    "android.database.Cursor": """
        public class Cursor implements AutoCloseable {
            public final List<Object[]> rows = new ArrayList<>();
            int at = -1;
            public boolean moveToNext() { return ++at < rows.size(); }
            public String getString(int n) { return (String) rows.get(at)[n]; }
            public long getLong(int n) { return (Long) rows.get(at)[n]; }
            public int getInt(int n) { return (Integer) rows.get(at)[n]; }
            public void close() {}
        }""",
    "android.database.sqlite.SQLiteException": "public class SQLiteException extends RuntimeException {}",
    "android.database.sqlite.SQLiteOpenHelper": """
        public abstract class SQLiteOpenHelper {
            public SQLiteOpenHelper(Context c, String name, Object factory, int version) {}
            public void setWriteAheadLoggingEnabled(boolean b) {}
            public void onConfigure(SQLiteDatabase db) {}
            public abstract void onCreate(SQLiteDatabase db);
            public abstract void onUpgrade(SQLiteDatabase db, int from, int to);
            public SQLiteDatabase getWritableDatabase() {
                if (SQLiteDatabase.broken) throw new SQLiteException();
                return SQLiteDatabase.ONE;
            }
            public SQLiteDatabase getReadableDatabase() { return getWritableDatabase(); }
            public void close() {}
        }""",
    # Holds rows, not SQL semantics. Only the arguments of each statement matter here.
    "android.database.sqlite.SQLiteDatabase": """
        public class SQLiteDatabase {
            static final SQLiteDatabase ONE = new SQLiteDatabase();
            public static volatile boolean broken;
            public static final List<Object[]> ROWS = new java.util.concurrent.CopyOnWriteArrayList<>();
            public void execSQL(String sql) {}
            public void execSQL(String sql, Object[] args) {
                if (!sql.startsWith("INSERT")) return;
                ROWS.removeIf(r -> r[0].equals(args[0]) && r[1].equals(args[1]));
                ROWS.add(args);
            }
            public android.database.Cursor rawQuery(String sql, String[] args) {
                android.database.Cursor c = new android.database.Cursor();
                for (Object[] r : ROWS) if (r[0].equals(args[0])) c.rows.add(new Object[] {r[1],r[2],r[3],r[4]});
                return c;
            }
            public int delete(String table, String where, String[] args) {
                ROWS.removeIf(r -> r[0].equals(args[0]));
                return 0;
            }
            public void beginTransactionNonExclusive() {}
            public void setTransactionSuccessful() {}
            public void endTransaction() {}
        }""",
    "android.net.Network": "public class Network {}",
    "android.net.NetworkCapabilities": """
        public class NetworkCapabilities {
            public static final int TRANSPORT_VPN = 4;
            public boolean hasTransport(int t) { return t == TRANSPORT_VPN; }
        }""",
    "android.net.LinkAddress": """
        public class LinkAddress {
            public java.net.InetAddress getAddress() {
                try { return java.net.InetAddress.getByAddress(new byte[] {100, 64, 0, 9}); }
                catch (java.net.UnknownHostException e) { throw new AssertionError(e); }
            }
        }""",
    "android.net.IpPrefix": """
        public class IpPrefix {
            public java.net.InetAddress getAddress() { return null; }
            public int getPrefixLength() { return 0; }
        }""",
    "android.net.RouteInfo": """
        public class RouteInfo {
            public static final int RTN_UNICAST = 1;
            public int getType() { return RTN_UNICAST; }
            public IpPrefix getDestination() { return null; }
        }""",
    "android.net.LinkProperties": """
        public class LinkProperties {
            public List<LinkAddress> getLinkAddresses() { return List.of(new LinkAddress()); }
            public List<RouteInfo> getRoutes() { return List.of(); }
        }""",
    "android.net.ConnectivityManager": """
        public class ConnectivityManager {
            public static volatile boolean vpn = true;
            public Network getActiveNetwork() { return vpn ? new Network() : null; }
            public Network[] getAllNetworks() { return new Network[0]; }
            public NetworkCapabilities getNetworkCapabilities(Network n) { return new NetworkCapabilities(); }
            public LinkProperties getLinkProperties(Network n) { return new LinkProperties(); }
        }""",
    # The JVM has no Android Keystore. test_android_native_ui.py covers the real encryption.
    "com.fleetwatch.app.nativeui.NativeSessionStore": """
        class NativeSessionStore {
            static final Map<String,byte[]> KEYS = new java.util.concurrent.ConcurrentHashMap<>();
            static volatile boolean broken;
            NativeSessionStore(Context c) {}
            void save(String scope, byte[] key, long expires) throws java.security.GeneralSecurityException {
                if (broken) throw new java.security.GeneralSecurityException();
                assert expires > System.currentTimeMillis() && expires < 99_999_999_999_999L;
                KEYS.clear();
                KEYS.put(scope, key.clone());
            }
            byte[] load(String scope) { byte[] key=KEYS.get(scope); return key==null ? null : key.clone(); }
            void clear() throws java.security.GeneralSecurityException, java.io.IOException { KEYS.clear(); }
        }""",
}
