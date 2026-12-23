use std::process::Command;

#[test]
fn ci_init_renders_max_size_into_gitlab_preset() {
    let dir = tempfile::tempdir().unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_soroban-forge"))
        .args([
            "ci-init",
            "--provider",
            "gitlab",
            "--max-size",
            "32768",
            "--path",
        ])
        .arg(dir.path())
        .output()
        .unwrap();

    assert!(output.status.success(), "{output:?}");
    let preset = std::fs::read_to_string(dir.path().join(".gitlab-ci.yml")).unwrap();
    assert!(preset.contains("MAX_WASM_BYTES=32768"), "{preset}");
    assert!(preset.contains("${MAX_WASM_BYTES} bytes"), "{preset}");
}
