use super::*;

#[test]
fn teardown_requires_all_three_explicit_zeros() {
    let proof =
        json!({"teardown_verified":true,"sessions":0,"active_assignments":0,"cu_per_hour":0});
    assert!(verified(&proof));
    for key in [
        "teardown_verified",
        "sessions",
        "active_assignments",
        "cu_per_hour",
    ] {
        let mut bad = proof.clone();
        bad.as_object_mut().unwrap().remove(key);
        assert!(!verified(&bad));
        for invalid in [json!(null), json!(1), json!("0"), json!(0.01), json!(false)] {
            bad[key] = invalid;
            assert!(!verified(&bad));
        }
    }
}

#[test]
fn command_wiring_rejects_credentials_in_arguments_without_echo() {
    let args = ["colab", "login", "secret-marker"].map(str::to_owned);
    let result = crate::run_args(&args);
    assert_eq!(result.exit_code, 2);
    assert!(!result.stderr.contains("secret-marker"));
    assert_eq!(
        crate::run_args(&["colab".into(), "--help".into()]).exit_code,
        0
    );
}
