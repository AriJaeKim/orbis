use super::*;

#[test]
fn transport_validates_before_rounding_and_preserves_real_zero() {
    let mut w = fw_meters::Window {
        usage_percent: 100.001,
        reset_at: 1_800_000_000.75,
    };
    assert!(window(300, &w).is_none());
    w.usage_percent = 0.0;
    assert_eq!(
        window(300, &w),
        Some(json!({"window_min":300,"pct":0.0,"resets_at_epoch":1800000000}))
    );
    w.reset_at = 0.0;
    assert!(window(300, &w).is_none());
}
