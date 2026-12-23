use std::process::Command;

#[test]
fn man_after_global_flag_generates_pages() {
    // Regression test for #887: `--color never man` used to fall through
    // to normal dispatch instead of the man shortcut.
    let dir = tempfile::tempdir().unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_soroban-forge"))
        .args(["--color", "never", "man", "--out-dir"])
        .arg(dir.path())
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(
        dir.path().join("soroban-forge.1").exists(),
        "expected soroban-forge.1 in {:?}, stdout: {}",
        dir.path(),
        String::from_utf8_lossy(&output.stdout)
    );
}
