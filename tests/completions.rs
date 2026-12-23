use std::process::Command;

#[test]
fn completions_powershell_generates_output() {
    let output = Command::new(env!("CARGO_BIN_EXE_soroban-forge"))
        .args(["completions", "powershell"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(
        !stdout.trim().is_empty(),
        "expected PowerShell completion script"
    );
    assert!(stdout.contains("soroban-forge"), "{stdout}");
}

#[test]
fn completions_help_lists_powershell() {
    let output = Command::new(env!("CARGO_BIN_EXE_soroban-forge"))
        .args(["completions", "--help"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("powershell"), "{stdout}");
}

#[test]
fn completions_without_shell_prints_usage_listing_supported_shells() {
    let output = Command::new(env!("CARGO_BIN_EXE_soroban-forge"))
        .args(["completions"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    let combined = String::from_utf8(output.stderr).unwrap();
    assert!(combined.contains("Usage:"), "{combined}");
    for shell in ["bash", "zsh", "fish", "powershell"] {
        assert!(combined.contains(shell), "missing {shell}: {combined}");
    }
    assert!(!combined.contains("unknown shell"), "{combined}");
}

#[test]
fn completions_after_global_flag_generates_output() {
    // Regression test for #887: `-q completions bash` used to fall through
    // to normal dispatch instead of the completions shortcut.
    for prefix in [&["-q"][..], &["--color", "never"][..]] {
        let output = Command::new(env!("CARGO_BIN_EXE_soroban-forge"))
            .args(prefix)
            .args(["completions", "bash"])
            .output()
            .unwrap();
        assert!(output.status.success(), "{prefix:?}: {output:?}");
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert!(
            stdout.contains("soroban-forge"),
            "{prefix:?}: expected bash completion script, got: {stdout}"
        );
    }
}
