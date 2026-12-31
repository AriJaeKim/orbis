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

import java.io.IOException;
import java.net.HttpURLConnection;
import java.net.Inet4Address;
import java.net.InetAddress;
import java.net.URI;
import java.net.URL;

/** Transport checks shared by the native home screen and foreground failover probes. */
public final class NativeTransport {
    private static final int HEALTH_TIMEOUT_MS = 3000;

    private NativeTransport() {}

    public static boolean hasActiveVpnTransport(Context context) {
        try {
            ConnectivityManager cm = (ConnectivityManager) context.getSystemService(Context.CONNECTIVITY_SERVICE);
            if (cm == null) {
                return false;
            }
            if (isTailscaleCgnatVpn(cm, cm.getActiveNetwork())) {
                return true;
            }
            @SuppressWarnings("deprecation")
            Network[] networks = cm.getAllNetworks();
            if (networks != null) {
                for (Network net : networks) {
                    if (isTailscaleCgnatVpn(cm, net)) {
                        return true;
                    }
                }
            }
            return false;
        } catch (RuntimeException ignored) {
            return false;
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
}
