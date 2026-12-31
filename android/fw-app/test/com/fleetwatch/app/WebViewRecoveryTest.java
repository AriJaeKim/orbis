package com.fleetwatch.app;

public final class WebViewRecoveryTest {
    public static void main(String[] args) {
        Object view = new Object();
        assert WebViewRecovery.requestUrl(null, req -> { throw new AssertionError(); }) == null;
        assert WebViewRecovery.requestUrl(view, req -> null) == null;
        assert "url".equals(WebViewRecovery.requestUrl(view, req -> "url"));
        for (String action : new String[]{"recreate", "finish"}) {
            StringBuilder order = new StringBuilder();
            Runnable detach = () -> order.append("detach ");
            Runnable recover = () -> order.append(action);
            assert WebViewRecovery.rendererGone(view, view, detach, recover);
            assert WebViewRecovery.rendererGone(null, view, detach, recover);
            assert WebViewRecovery.rendererGone(new Object(), view, detach, recover);
            assert order.toString().equals("detach " + action);
        }
    }
}
