use std::env;

const COMMIT_HEX_LEN: usize = 40;
fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=../fw-daemon/build.rs");
    for var in ["ORBIS_BUILD_COMMIT", "ORBIS_BUILD_CLEAN", "TARGET"] {
        println!("cargo:rerun-if-env-changed={var}");
    }
    let target = env::var("TARGET").expect("cargo target");
    assert!(
        target
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
    );
    let sha = env::var("ORBIS_BUILD_COMMIT").unwrap_or_default();
    let clean = env::var("ORBIS_BUILD_CLEAN").as_deref() == Ok("1")
        && sha.len() == COMMIT_HEX_LEN
        && sha
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase());
    let commit = if clean {
        format!("\"{sha}\"")
    } else {
        "null".into()
    };
    println!(
        "cargo:rustc-env=ORBIS_BUILD_COMMIT={}",
        if clean { &sha } else { "" }
    );
    println!("cargo:rustc-env=ORBIS_BUILD_CLEAN={clean}");
    println!("cargo:rustc-env=ORBIS_BUILD_TARGET={target}");
    let payload =
        format!(r#"{{"clean":{clean},"commit_sha":{commit},"protocol":1,"target":"{target}"}}"#);
    let frame = format!("ORBIS_GOLDEN_V1_BEGIN{payload}ORBIS_GOLDEN_V1_END");
    println!("cargo:rustc-env=ORBIS_GOLDEN_FRAME={frame}");
}
