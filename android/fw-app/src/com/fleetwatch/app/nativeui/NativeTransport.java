package com.fleetwatch.app.nativeui;

import android.content.Context;
import android.net.ConnectivityManager;
import android.net.IpPrefix;
import android.net.LinkAddress;
import android.net.LinkProperties;
import android.net.Network;
import android.net.NetworkCapabilities;
import android.net.RouteInfo;
import android.os.Build;

import com.fleetwatch.app.ApkUpdateVerifier;

import java.io.ByteArrayOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.net.HttpURLConnection;
import java.net.Inet4Address;
import java.net.InetAddress;
import java.net.URI;
import java.net.URL;
import java.nio.charset.StandardCharsets;
import java.util.Collections;
import java.util.Map;

/** Transport checks shared by the native home screen and foreground failover probes. */
public final class NativeTransport {
    private static final int HEALTH_TIMEOUT_MS = 3000;
    private static final int MAX_REPLY_BYTES = 1 << 20;

    private NativeTransport() {}

    public static boolean hasActiveVpnTransport(Context context) {
        return activeVpn(context) != null;
    }

    /** The connected Tailscale VPN, or null. */
    private static Network activeVpn(Context context) {
        try {
            ConnectivityManager cm = (ConnectivityManager) context.getSystemService(Context.CONNECTIVITY_SERVICE);
            if (cm == null) {
                return null;
            }
            Network active = cm.getActiveNetwork();
            if (isTailscaleCgnatVpn(cm, active)) {
                return active;
            }
            @SuppressWarnings("deprecation")
            Network[] networks = cm.getAllNetworks();
            if (networks != null) {
                for (Network net : networks) {
                    if (isTailscaleCgnatVpn(cm, net)) {
                        return net;
                    }
                }
            }
            return null;
        } catch (RuntimeException ignored) {
            return null;
        }
    }

    private static boolean isTailscaleCgnatVpn(ConnectivityManager cm, Network net) {
        if (net == null) {
            return false;
        }
        NetworkCapabilities caps = cm.getNetworkCapabilities(net);
        if (caps == null || !caps.hasTransport(NetworkCapabilities.TRANSPORT_VPN)) {
            return false;
        }
        LinkProperties lp = cm.getLinkProperties(net);
        if (lp == null) {
            return false;
        }
        for (LinkAddress addr : lp.getLinkAddresses()) {
            InetAddress inet = addr != null ? addr.getAddress() : null;
            if (inet instanceof Inet4Address
                    && ApkUpdateVerifier.isTailscaleCgnatIpv4Bytes(inet.getAddress())) {
                return true;
            }
        }
        for (RouteInfo route : lp.getRoutes()) {
            if (route == null) {
                continue;
            }
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU
                    && route.getType() != RouteInfo.RTN_UNICAST) {
                continue;
            }
            IpPrefix dest = route.getDestination();
            InetAddress inet = dest != null ? dest.getAddress() : null;
            if (inet instanceof Inet4Address
                    && ApkUpdateVerifier.isTailscaleCgnatRoute(
                            inet.getAddress(), dest.getPrefixLength())) {
                return true;
            }
        }
        return false;
    }

    public static int healthStatus(String url) throws IOException {
        URL endpoint = URI.create(url).resolve("/v1/health").toURL();
        HttpURLConnection request = (HttpURLConnection) endpoint.openConnection();
        try {
            request.setInstanceFollowRedirects(false);
            request.setConnectTimeout(HEALTH_TIMEOUT_MS);
            request.setReadTimeout(HEALTH_TIMEOUT_MS);
            request.setUseCaches(false);
            return request.getResponseCode();
        } finally {
            request.disconnect();
        }
    }

    /** A bounded JSON reply. The body is empty unless the status is 200. */
    static final class Reply {
        final int status;
        final Map<String, Object> body;

        Reply(int status, Map<String, Object> body) {
            this.status = status;
            this.body = body;
        }

        boolean ok() {
            return status == HttpURLConnection.HTTP_OK;
        }
    }

    /**
     * Opens a connection that may carry a credential. Plain HTTP is bound to the VPN network, so it
     * fails instead of falling back to another network when the VPN stops.
     */
    static HttpURLConnection open(Context context, String origin, String path) throws IOException {
        if (!ApkUpdateVerifier.isValidServerUrl(origin)) throw new IOException("Transport not allowed");
        try {
            URI base = URI.create(origin);
            URL url = base.resolve(path).toURL();
            if ("https".equalsIgnoreCase(base.getScheme())) return (HttpURLConnection) url.openConnection();
            Network vpn = activeVpn(context);
            if (vpn == null) throw new IOException("Transport not allowed");
            return (HttpURLConnection) vpn.openConnection(url);
        } catch (RuntimeException unusable) {
            throw new IOException("Transport not available");
        }
    }

    /** Opens an absolute URL under the same rule as {@link #open}. */
    public static HttpURLConnection openUrl(Context context, String url) throws IOException {
        try {
            URI target = URI.create(url);
            return open(context, target.getScheme() + "://" + target.getRawAuthority(), url);
        } catch (RuntimeException invalid) {
            throw new IOException("Transport not available");
        }
    }

    /** GET, or POST when there is a JSON body. Errors never carry the URL, token or reply. */
    static Reply request(Context context, String origin, String path, byte[] token, String json)
            throws IOException {
        HttpURLConnection request = open(context, origin, path);
        try {
            request.setInstanceFollowRedirects(false);
            request.setConnectTimeout(HEALTH_TIMEOUT_MS);
            request.setReadTimeout(HEALTH_TIMEOUT_MS);
            request.setUseCaches(false);
            request.setRequestProperty("Accept", "application/json");
            request.setRequestProperty("Authorization",
                    "Bearer " + new String(token, StandardCharsets.US_ASCII));
            if (json != null) {
                byte[] body = json.getBytes(StandardCharsets.UTF_8);
                request.setRequestMethod("POST");
                request.setRequestProperty("Content-Type", "application/json");
                request.setDoOutput(true);
                try (OutputStream out = request.getOutputStream()) {
                    out.write(body);
                }
            }
            int status = request.getResponseCode();
            if (status != HttpURLConnection.HTTP_OK) return new Reply(status, Collections.emptyMap());
            try (InputStream in = request.getInputStream()) {
                return new Reply(status, ApkUpdateVerifier.parseJsonObject(readBounded(in)));
            }
        } catch (RuntimeException unusable) {
            throw new IOException("Unusable reply");
        } finally {
            request.disconnect();
        }
    }

    private static String readBounded(InputStream in) throws IOException {
        ByteArrayOutputStream data = new ByteArrayOutputStream();
        byte[] buffer = new byte[8192];
        for (int count; (count = in.read(buffer)) != -1; ) {
            if (data.size() + count > MAX_REPLY_BYTES) throw new IOException("Oversize reply");
            data.write(buffer, 0, count);
        }
        return new String(data.toByteArray(), StandardCharsets.UTF_8);
    }
}
