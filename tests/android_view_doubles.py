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
            public int textWrites;
            public int colorWrites;
            public TextView(Context c) { super(c); }
            public String getText() { return text; }
            public void setText(CharSequence s) { text=s.toString(); textWrites++; }
            public void setTextSize(float f) {}
            public void setTextColor(int c) { colorWrites++; }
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
    "android.content.SharedPreferences": """
        public class SharedPreferences {
            public interface Editor {
                Editor clear();
                Editor putString(String k, String v);
                Editor putBoolean(String k, boolean v);
                boolean commit();
            }
            public static final List<String> commitThreads = new java.util.concurrent.CopyOnWriteArrayList<>();
            final Map<String,String> values = new java.util.concurrent.ConcurrentHashMap<>();
            public boolean fail;
            public String getString(String k, String d) { return values.getOrDefault(k, d); }
            public boolean getBoolean(String k, boolean d) { return Boolean.parseBoolean(getString(k, "" + d)); }
            public Editor edit() {
                return new Editor() {
                    public Editor clear() { values.clear(); return this; }
                    public Editor putString(String k, String v) {
                        if (v == null) values.remove(k); else values.put(k, v);
                        return this;
                    }
                    public Editor putBoolean(String k, boolean v) { return putString(k, "" + v); }
                    public boolean commit() {
                        commitThreads.add(Thread.currentThread().getName());
                        return !fail;
                    }
                };
            }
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
    "android.net.Network": """
        public class Network {
            static final Network WIFI = new Network(), VPN = new Network();
            /** Connections opened on the VPN network. Each one must carry the only copy of a request. */
            public static final java.util.concurrent.atomic.AtomicInteger bound =
                    new java.util.concurrent.atomic.AtomicInteger();
            public static volatile RuntimeException failure;
            public java.net.URLConnection openConnection(java.net.URL url) throws java.io.IOException {
                assert this == VPN : "credential sent outside the VPN";
                if (failure != null) throw failure;
                bound.incrementAndGet();
                return url.openConnection();
            }
        }""",
    "android.net.NetworkCapabilities": """
        public class NetworkCapabilities {
            public static final int TRANSPORT_VPN = 4;
            final boolean vpn;
            NetworkCapabilities(boolean vpn) { this.vpn=vpn; }
            public boolean hasTransport(int t) { return vpn && t == TRANSPORT_VPN; }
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
            /** With split set, the VPN is connected but is not the default network. */
            public static volatile boolean vpn = true, split;
            public Network getActiveNetwork() { return vpn && !split ? Network.VPN : Network.WIFI; }
            public Network[] getAllNetworks() {
                return vpn ? new Network[] {Network.WIFI, Network.VPN} : new Network[] {Network.WIFI};
            }
            public NetworkCapabilities getNetworkCapabilities(Network n) {
                return new NetworkCapabilities(n == Network.VPN);
            }
            public LinkProperties getLinkProperties(Network n) { return new LinkProperties(); }
        }""",
    "android.security.keystore.KeyProperties": """
        public class KeyProperties {
            public static final String KEY_ALGORITHM_AES="AES", BLOCK_MODE_GCM="GCM", ENCRYPTION_PADDING_NONE="NoPadding";
            public static final int PURPOSE_ENCRYPT=1, PURPOSE_DECRYPT=2;
        }""",
    "android.security.keystore.KeyGenParameterSpec": """
        public class KeyGenParameterSpec implements java.security.spec.AlgorithmParameterSpec {
            public String alias;
            public static class Builder {
                final KeyGenParameterSpec spec = new KeyGenParameterSpec();
                public Builder(String alias, int purposes) { spec.alias=alias; }
                public Builder setKeySize(int n) { return this; }
                public Builder setBlockModes(String m) { return this; }
                public Builder setEncryptionPaddings(String p) { return this; }
                public Builder setRandomizedEncryptionRequired(boolean b) { return this; }
                public KeyGenParameterSpec build() { return spec; }
            }
        }""",
    # An in-memory AndroidKeyStore provider, so the real NativeSessionStore runs on a JVM.
    "com.fleetwatch.app.nativeui.TestKeystore": """
        public class TestKeystore extends java.security.Provider {
            static final Map<String,java.security.Key> KEYS = new java.util.concurrent.ConcurrentHashMap<>();
            static volatile boolean broken;
            TestKeystore() {
                super("AndroidKeyStore", "1", "test");
                put("KeyStore.AndroidKeyStore", Store.class.getName());
                put("KeyGenerator.AES", Generator.class.getName());
            }
            public static class Generator extends javax.crypto.KeyGeneratorSpi {
                String alias;
                protected void engineInit(java.security.SecureRandom r) {}
                protected void engineInit(int n, java.security.SecureRandom r) {}
                protected void engineInit(java.security.spec.AlgorithmParameterSpec s, java.security.SecureRandom r) {
                    alias=((android.security.keystore.KeyGenParameterSpec) s).alias;
                }
                protected javax.crypto.SecretKey engineGenerateKey() {
                    byte[] raw=new byte[32];
                    new java.security.SecureRandom().nextBytes(raw);
                    javax.crypto.SecretKey key=new javax.crypto.spec.SecretKeySpec(raw, "AES");
                    KEYS.put(alias, key);
                    return key;
                }
            }
            public static class Store extends java.security.KeyStoreSpi {
                public java.security.Key engineGetKey(String a, char[] p) throws java.security.UnrecoverableKeyException {
                    if (broken) throw new java.security.UnrecoverableKeyException();
                    return KEYS.get(a);
                }
                public void engineDeleteEntry(String a) { KEYS.remove(a); }
                public void engineLoad(java.io.InputStream in, char[] p) {}
                public void engineStore(java.io.OutputStream out, char[] p) {}
                public boolean engineContainsAlias(String a) { return KEYS.containsKey(a); }
                public boolean engineIsKeyEntry(String a) { return KEYS.containsKey(a); }
                public boolean engineIsCertificateEntry(String a) { return false; }
                public int engineSize() { return KEYS.size(); }
                public Enumeration<String> engineAliases() { return Collections.enumeration(KEYS.keySet()); }
                public Date engineGetCreationDate(String a) { return null; }
                public String engineGetCertificateAlias(java.security.cert.Certificate c) { return null; }
                public java.security.cert.Certificate engineGetCertificate(String a) { return null; }
                public java.security.cert.Certificate[] engineGetCertificateChain(String a) { return null; }
                public void engineSetCertificateEntry(String a, java.security.cert.Certificate c) {}
                public void engineSetKeyEntry(String a, byte[] k, java.security.cert.Certificate[] c) {}
                public void engineSetKeyEntry(String a, java.security.Key k, char[] p, java.security.cert.Certificate[] c) {}
            }
        }""",
}
