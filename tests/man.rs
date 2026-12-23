use std::process::Command;

#[test]
fn man_writes_pages_to_requested_directory_with_either_flag_form() {
    for use_equals in [false, true] {
        let working_dir = tempfile::tempdir().unwrap();
        let out_dir = working_dir.path().join("manual pages");
        let mut command = Command::new(env!("CARGO_BIN_EXE_soroban-forge"));
        command
            .current_dir(working_dir.path())
            .env("SOROBAN_FORGE_NO_UPDATE_CHECK", "1")
            .arg("man");
        if use_equals {
            command.arg("--out-dir=manual pages");
        } else {
            command.args(["--out-dir", "manual pages"]);
        }

        let output = command.output().unwrap();

        assert!(output.status.success(), "{output:?}");
        assert!(out_dir.join("soroban-forge.1").is_file(), "{output:?}");
        assert!(out_dir.join("soroban-forge-new.1").is_file());
        assert!(!working_dir.path().join("soroban-forge.1").exists());
    }
}

#[test]
fn man_defaults_to_current_directory() {
    let working_dir = tempfile::tempdir().unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_soroban-forge"))
        .current_dir(working_dir.path())
        .env("SOROBAN_FORGE_NO_UPDATE_CHECK", "1")
        .arg("man")
        .output()
        .unwrap();

    assert!(output.status.success(), "{output:?}");
    assert!(working_dir.path().join("soroban-forge.1").is_file());
}

#[test]
fn man_rejects_a_missing_output_directory_value() {
    let working_dir = tempfile::tempdir().unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_soroban-forge"))
        .current_dir(working_dir.path())
        .env("SOROBAN_FORGE_NO_UPDATE_CHECK", "1")
        .args(["man", "--out-dir"])
        .output()
        .unwrap();

    assert!(!output.status.success(), "{output:?}");
    assert!(!working_dir.path().join("soroban-forge.1").exists());
}
