package com.fleetwatch.app;

public final class UpdateGuardTest {
    public static void main(String[] args) {
        UpdateGuard guard = new UpdateGuard();
        int[] commits = {0};
        assert guard.runIfActive(() -> commits[0]++);
        guard.cancel();
        assert !guard.runIfActive(() -> commits[0]++);
        assert commits[0] == 1;
        assert !UpdateGuard.launch(null);
        assert !UpdateGuard.launch(() -> { throw new SecurityException(); });
        assert !UpdateGuard.launch(() -> { throw new IllegalStateException(); });
        assert UpdateGuard.launch(() -> {});
        assert !UpdateGuard.accepts(-1, -1, 0);
        assert !UpdateGuard.accepts(5, 6, 0);
        assert !UpdateGuard.accepts(5, 5, Integer.MIN_VALUE);
        assert UpdateGuard.accepts(5, 5, 9);
        assert UpdateGuard.accepts(5, 5, -1);
        assert UpdateGuard.accepts(5, 5, 0);
        assert UpdateGuard.accepts(5, 5, 8);
    }
}
