use std::process::Command;

#[test]
fn ci_init_provider_help_lists_every_available_provider() {
    let output = Command::new(env!("CARGO_BIN_EXE_soroban-forge"))
        .args(["ci-init", "--help"])
        .output()
        .unwrap();

    assert!(output.status.success(), "{output:?}");
    let help = String::from_utf8(output.stdout).unwrap();
    for provider in soroban_forge_ci_presets::available_providers() {
        assert!(
            help.contains(provider),
            "provider {provider:?} missing from ci-init help:\n{help}"
        );
    }
}
