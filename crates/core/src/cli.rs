//! Command construction and dispatch.
//!
//! # External subcommands
//!
//! Unknown subcommands are dispatched to a `soroban-forge-<name>` binary on
//! PATH (like cargo).  The external binary inherits our stdio and receives
//! everything after the subcommand name on the original argv.  Global flags
//! consumed by `soroban-forge` *before* the subcommand name are forwarded as
//! environment variables following the `SOROBAN_FORGE_*` convention:
//! `--verbose`/`-v` → `SOROBAN_FORGE_VERBOSE=1`, `--quiet` →
//! `SOROBAN_FORGE_QUIET=1`, `--json` → `SOROBAN_FORGE_JSON=1` and `--yes` →
//! `SOROBAN_FORGE_YES=1`.

use std::ffi::OsStr;

use clap::{Arg, ArgAction, ArgMatches, Command};

use crate::error::{ForgeError, Result};
use crate::plugin::{ForgeContext, ForgePlugin};
use crate::timeout::parse_timeout_secs;

/// The soroban-sdk version pinned into generated projects — kept in sync with
/// `soroban_forge_scaffold::SOROBAN_SDK_VERSION` via a build-time constant.
/// Duplicated here so core does not depend on scaffold.
pub const SDK_VERSION: &str = "26.1.0";

/// Build the extended version string shown by `--version`:
///   `<pkg-version> (commit <hash>, soroban-sdk <sdk>)`
fn version_string() -> &'static str {
    // Use a `Box::leak` so we can return a `&'static str` without a global.
    let git_hash = option_env!("SOROBAN_FORGE_GIT_HASH").unwrap_or("unknown");
    let s = format!(
        "{} (commit {}, soroban-sdk {})",
        env!("CARGO_PKG_VERSION"),
        git_hash,
        SDK_VERSION,
    );
    Box::leak(s.into_boxed_str())
}

/// Levenshtein edit distance.
pub fn edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let (m, n) = (a.len(), b.len());
    let mut dp = vec![vec![0usize; n + 1]; m + 1];
    for i in 0..=m {
        dp[i][0] = i;
    }
    for j in 0..=n {
        dp[0][j] = j;
    }
    for i in 1..=m {
        for j in 1..=n {
            let cost = if a[i - 1] == b[j - 1] { 0 } else { 1 };
            dp[i][j] = (dp[i - 1][j] + 1)
                .min(dp[i][j - 1] + 1)
                .min(dp[i - 1][j - 1] + cost);
        }
    }
    dp[m][n]
}
pub fn closest_match<'a>(input: &str, candidates: &[&'a str], threshold: usize) -> Option<&'a str> {
    candidates
        .iter()
        .map(|c| (*c, edit_distance(input, c)))
        .filter(|(_, d)| *d <= threshold)
        .min_by_key(|(_, d)| *d)
        .map(|(c, _)| c)
}
pub fn env_flag(name: &str) -> bool {
    if let Ok(v) = std::env::var(name) {
        let lower = v.to_ascii_lowercase();
        match lower.as_str() {
            "1" | "true" | "yes" => true,
            "0" | "false" | "no" => false,
            _ if !v.is_empty() => {
                log::warn!(
                    "environment variable {}={} is not recognized; treating as false",
                    name,
                    v
                );
                false
            }
            _ => false,
        }
    } else {
        false
    }
}

/// Build the top-level `soroban-forge` command from the registered plugins.
pub fn build_command(plugins: &[Box<dyn ForgePlugin>]) -> Command {
    let version_str = version_string();
    let mut cmd = Command::new("soroban-forge")
        .version(version_str)
        .about(
            "Scaffolding, test-harness and CI toolkit for Soroban smart contracts on Stellar (CLI)",
        )
        .subcommand_required(false)
        .arg_required_else_help(true)
        .allow_external_subcommands(true)
        .after_help(
            "See all installed subcommands with `soroban-forge --list`\n\n\
             Global flags given before an external subcommand (--verbose, --quiet, --json, --yes) \
             are forwarded to it as SOROBAN_FORGE_VERBOSE, SOROBAN_FORGE_QUIET, SOROBAN_FORGE_JSON \
             and SOROBAN_FORGE_YES environment variables.",
        )
        .arg(
            Arg::new("list")
                .long("list")
                .action(ArgAction::SetTrue)
                .help("List all installed subcommands"),
        )
        .arg(
            Arg::new("verbose")
                .long("verbose")
                .short('v')
                .global(true)
                .action(ArgAction::Count)
                .help("Increase log verbosity (-v debug, -vv trace)"),
        )
        .arg(
            Arg::new("quiet")
                .long("quiet")
                .short('q')
                .global(true)
                .action(ArgAction::SetTrue)
                .help("Suppress informational command output"),
        )
        .arg(
            Arg::new("json")
                .long("json")
                .global(true)
                .action(ArgAction::SetTrue)
                .help("Emit machine-readable JSON output"),
        )
        .arg(
            Arg::new("yes")
                .long("yes")
                .short('y')
                .global(true)
                .action(ArgAction::SetTrue)
                .help("Auto-confirm all interactive prompts"),
        )
        .arg(
            Arg::new("log-file")
                .long("log-file")
                .global(true)
                .value_name("PATH")
                .help("Also write structured JSON logs to PATH"),
        )
        .arg(
            Arg::new("log-level")
                .long("log-level")
                .global(true)
                .value_name("LEVEL")
                .help("Override the log level for console and file output"),
        )
        .arg(
            Arg::new("cwd")
                .long("cwd")
                .short('C')
                .global(true)
                .value_name("DIR")
                .help("Run as if started in DIR"),
        )
        .arg(
            Arg::new("offline")
                .long("offline")
                .global(true)
                .action(ArgAction::SetTrue)
                .help("Disable all network access"),
        )
        .arg(
            Arg::new("color")
                .long("color")
                .global(true)
                .value_name("WHEN")
                .value_parser(["auto", "always", "never"])
                .default_value("auto")
                .help("Control color output: auto (default), always, or never"),
        )
        .arg(
            Arg::new("timeout")
                .long("timeout")
                .global(true)
                .value_name("SECS")
                .help("Override the timeout (whole seconds, > 0) for network-capable operations"),
        )
        .arg(
            Arg::new("config")
                .long("config")
                .global(true)
                .value_name("PATH")
                .help("Load defaults from PATH instead of discovering forge.toml"),
        );
    for plugin in plugins {
        cmd = cmd.subcommand(plugin.command());
    }
    cmd = cmd.subcommand(
        Command::new("completions")
            .about("Generate shell completion scripts and print them to stdout")
            .arg(
                Arg::new("shell")
                    .value_name("SHELL")
                    .required(true)
                    .value_parser(["bash", "zsh", "fish", "powershell"])
                    .help("Shell to generate completions for"),
            ),
    );
    cmd = cmd.subcommand(
        Command::new("man")
            .about("Generate man pages for soroban-forge and its subcommands")
            .arg(
                Arg::new("out-dir")
                    .long("out-dir")
                    .value_name("DIR")
                    .default_value(".")
                    .help("Directory to write man pages into (default: current directory)"),
            ),
    );
    cmd
}

/// Route parsed matches to the owning plugin or an external subcommand.
pub fn dispatch(plugins: &[Box<dyn ForgePlugin>], matches: &ArgMatches) -> Result<()> {
    let verbose = matches
        .get_count("verbose")
        .max(if env_flag("SOROBAN_FORGE_VERBOSE") {
            1
        } else {
            0
        });
    let quiet = matches.get_flag("quiet") || env_flag("SOROBAN_FORGE_QUIET");
    let json = matches.get_flag("json") || env_flag("SOROBAN_FORGE_JSON");
    let yes = matches.get_flag("yes") || env_flag("SOROBAN_FORGE_YES");
    let offline = matches.get_flag("offline") || env_flag("SOROBAN_FORGE_OFFLINE");
    let timeout_secs = matches
        .get_one::<String>("timeout")
        .map(|value| parse_timeout_secs(value))
        .transpose()?;
    let (name, sub_matches) = matches
        .subcommand()
        .ok_or_else(|| ForgeError::InvalidArgument("a subcommand is required".into()))?;
    let name = match name {
        "n" => "new",
        "ti" => "test-init",
        "dr" => "doctor",
        other => other,
    };

    // Try a built-in plugin first.
    if let Some(plugin) = plugins.iter().find(|p| p.name() == name) {
        let cwd = if let Some(dir) = matches.get_one::<String>("cwd") {
            let path = std::path::PathBuf::from(dir);
            if !path.is_dir() {
                return Err(ForgeError::InvalidArgument(format!(
                    "--cwd path `{}` is not a directory",
                    path.display()
                )));
            }
            path.canonicalize().map_err(|e| {
                ForgeError::InvalidArgument(format!(
                    "cannot resolve --cwd `{}`: {e}",
                    path.display()
                ))
            })?
        } else {
            std::env::current_dir().map_err(ForgeError::io("determining current directory"))?
        };
        let ctx = ForgeContext::with_options(
            cwd,
            verbose,
            quiet,
            json,
            yes,
            offline,
            matches.get_one::<String>("log-level").cloned(),
            timeout_secs,
            matches
                .get_one::<String>("config")
                .map(std::path::PathBuf::from),
        )?;
        ctx.progress(&format!("running {name}"));
        log::debug!("dispatching to plugin `{}`", plugin.name());
        plugin.pre_run(sub_matches, &ctx)?;
        let result = plugin.run(sub_matches, &ctx);
        plugin.post_run(sub_matches, &ctx)?;
        return result;
    }

    // External plugins are outside forge's control and could access the network.
    if offline {
        return Err(ForgeError::InvalidArgument(format!(
            "external subcommand `{name}` is unavailable in offline mode"
        )));
    }

    let plugin_names: Vec<&str> = plugins.iter().map(|p| p.name()).collect();
    if let Some(suggestion) = closest_match(name, &plugin_names, 3) {
        eprintln!("unknown subcommand `{name}`. Did you mean `{suggestion}`?");
    }
    try_run_external(
        name,
        sub_matches,
        &external_forward_env(verbose, quiet, json, yes),
    )
}

/// Returns `true` when `err` is a broken-pipe failure, i.e. stdout was closed
/// early by a downstream reader (for example `soroban-forge templates | head`).
///
/// Rust's `println!`/`print!` panic on a closed stdout, so the panic payload
/// carries the message `failed printing to stdout: Broken pipe (os error 32)`.
/// We detect both the panic payload and a plain `io::Error` of kind
/// `BrokenPipe` so callers can exit quietly instead of reporting an error.
pub fn is_broken_pipe(err: &(dyn std::any::Any + Send)) -> bool {
    if let Some(s) = err.downcast_ref::<&str>() {
        return s.contains("Broken pipe") || s.contains("broken pipe");
    }
    if let Some(s) = err.downcast_ref::<String>() {
        return s.contains("Broken pipe") || s.contains("broken pipe");
    }
    if let Some(io) = err.downcast_ref::<std::io::Error>() {
        return io.kind() == std::io::ErrorKind::BrokenPipe;
    }
    false
}

/// Exit code used when stdout is closed early (128 + SIGPIPE), matching the
/// convention used by shells and coreutils.
pub const BROKEN_PIPE_EXIT_CODE: i32 = 141;

/// Entry point used by the `soroban-forge` binary: parse `std::env::args`,
/// initialise logging and dispatch.  clap handles `--help`/`--version`/usage
/// errors itself (printing and exiting), as users expect.
pub fn run(plugins: Vec<Box<dyn ForgePlugin>>) -> Result<()> {
    let cmd = build_command(&plugins);
    let matches = cmd.get_matches();

    // --list must be handled before logging / dispatch so it works even
    // when there is no subcommand.
    if matches.get_flag("list") {
        list_subcommands(&plugins, matches.get_flag("json"));
        return Ok(());
    }

    // Resolve color preference: --color flag wins; NO_COLOR env var disables
    // color when the flag is left at its default ("auto").
    let color_when = matches
        .get_one::<String>("color")
        .map(String::as_str)
        .unwrap_or("auto");
    let use_color = resolve_color(color_when);
    crate::logging::init_with_color(
        matches.get_count("verbose"),
        matches
            .get_one::<String>("log-file")
            .map(std::path::Path::new),
        use_color,
    )?;

    let is_json = matches.get_flag("json");
    let result = dispatch(&plugins, &matches);
    if let Err(ref err) = result {
        if is_json {
            let json_err = serde_json::json!({
                "error": err.to_string(),
                "exit_code": i32::from(err.exit_code())
            });
            eprintln!("{}", serde_json::to_string_pretty(&json_err).unwrap());
            std::process::exit(err.exit_code().into());
        }
    }
    result
}

/// Determine whether color should be used given `--color WHEN` and the
/// `NO_COLOR` environment variable.
///
/// - `"never"` → always disable
/// - `"always"` → always enable (even if `NO_COLOR` is set)
/// - `"auto"` (default) → disable when `NO_COLOR` is set to any non-empty
///   value, otherwise leave it to `env_logger`'s own auto-detection
pub fn resolve_color(when: &str) -> bool {
    match when {
        "never" => false,
        "always" => true,
        _ => {
            // "auto": honour NO_COLOR (https://no-color.org/)
            match std::env::var("NO_COLOR") {
                Ok(v) if !v.is_empty() => false,
                _ => true, // let env_logger do its own tty detection
            }
        }
    }
}

// ---------------------------------------------------------------------------
// External subcommand helpers
// ---------------------------------------------------------------------------

/// Environment variables that carry the global flags consumed before an
/// external subcommand name, using the `SOROBAN_FORGE_*` convention.
fn external_forward_env(
    verbose: u8,
    quiet: bool,
    json: bool,
    yes: bool,
) -> Vec<(&'static str, &'static str)> {
    let mut env = Vec::new();
    if verbose > 0 {
        env.push(("SOROBAN_FORGE_VERBOSE", "1"));
    }
    if quiet {
        env.push(("SOROBAN_FORGE_QUIET", "1"));
    }
    if json {
        env.push(("SOROBAN_FORGE_JSON", "1"));
    }
    if yes {
        env.push(("SOROBAN_FORGE_YES", "1"));
    }
    env
}

/// Look up `soroban-forge-{name}` on PATH and exec it with the remaining
/// arguments and the forwarded global-flag environment.  The child inherits
/// our stdio and its exit code becomes ours.
fn try_run_external(
    name: &str,
    sub_matches: &ArgMatches,
    forward_env: &[(&str, &str)],
) -> Result<()> {
    let bin = format!("soroban-forge-{name}");

    let ext_args: Vec<&OsStr> = sub_matches
        .get_many::<std::ffi::OsString>("")
        .unwrap_or_default()
        .map(|s| s.as_os_str())
        .collect();

    let mut cmd = std::process::Command::new(&bin);
    cmd.args(&ext_args);
    cmd.envs(forward_env.iter().copied());
    cmd.stdin(std::process::Stdio::inherit());
    cmd.stdout(std::process::Stdio::inherit());
    cmd.stderr(std::process::Stdio::inherit());

    match cmd.status() {
        Ok(status) => {
            std::process::exit(status.code().unwrap_or(1));
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(ForgeError::InvalidArgument(
            format!("unknown subcommand `{name}`"),
        )),
        Err(e) => Err(ForgeError::Io {
            context: format!("running `{bin}`"),
            source: e,
        }),
    }
}

/// Print all subcommands (built-in + external) to stdout.
fn list_subcommands(plugins: &[Box<dyn ForgePlugin>], json: bool) {
    let mut builtins: Vec<&str> = plugins.iter().map(|p| p.name()).collect();
    builtins.sort();
    let externals = find_external_subcommands();

    if json {
        let output = serde_json::json!({
            "builtin": builtins,
            "external": externals,
        });
        println!("{}", serde_json::to_string(&output).unwrap());
        return;
    }

    println!("Installed subcommands:");
    println!();
    println!("  Built-in:");
    for name in &builtins {
        println!("    {name}");
    }

    if !externals.is_empty() {
        println!("  External:");
        for name in &externals {
            println!("    {name}");
        }
    }
}

/// Scan `PATH` for `soroban-forge-*` binaries and return their subcommand
/// names (the part after the prefix), deduplicated and sorted.
fn find_external_subcommands() -> Vec<String> {
    match std::env::var_os("PATH") {
        Some(path_var) => find_external_subcommands_in(&path_var),
        None => Vec::new(),
    }
}

/// [`find_external_subcommands`] over an explicit `PATH`-style value.
fn find_external_subcommands_in(path_var: &OsStr) -> Vec<String> {
    let prefix = "soroban-forge-";
    let mut seen = Vec::new();

    for dir in std::env::split_paths(path_var) {
        if let Ok(entries) = std::fs::read_dir(dir) {
            for entry in entries.flatten() {
                let name = entry.file_name();
                let s = name.to_string_lossy();
                if let Some(stripped) = s.strip_prefix(prefix) {
                    if !is_executable(&entry.path()) {
                        continue;
                    }
                    let sub = stripped.to_string();
                    if !seen.contains(&sub) {
                        seen.push(sub);
                    }
                }
            }
        }
    }

    seen.sort();
    seen
}

/// Whether `path` is a regular file with an executable permission bit set.
#[cfg(unix)]
fn is_executable(path: &std::path::Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .map(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

#[cfg(not(unix))]
fn is_executable(_path: &std::path::Path) -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    struct DummyPlugin {
        ran: Arc<AtomicBool>,
    }

    impl ForgePlugin for DummyPlugin {
        fn name(&self) -> &'static str {
            "dummy"
        }

        fn command(&self) -> Command {
            Command::new("dummy")
                .about("test plugin")
                .arg(Arg::new("flag").long("flag").action(ArgAction::SetTrue))
        }

        fn run(&self, matches: &ArgMatches, _ctx: &ForgeContext) -> Result<()> {
            assert!(matches.get_flag("flag"));
            self.ran.store(true, Ordering::SeqCst);
            Ok(())
        }
    }

    fn dummy() -> (Vec<Box<dyn ForgePlugin>>, Arc<AtomicBool>) {
        let ran = Arc::new(AtomicBool::new(false));
        let plugins: Vec<Box<dyn ForgePlugin>> = vec![Box::new(DummyPlugin { ran: ran.clone() })];
        (plugins, ran)
    }

    #[test]
    fn help_lists_plugin_subcommands() {
        let (plugins, _) = dummy();
        let help = build_command(&plugins).render_long_help().to_string();
        assert!(help.contains("dummy"));
        assert!(help.contains("test plugin"));
    }

    #[test]
    fn help_lists_list_flag() {
        let (plugins, _) = dummy();
        let help = build_command(&plugins).render_long_help().to_string();
        assert!(help.contains("--list"));
        assert!(help.contains("List all installed subcommands"));
    }

    #[test]
    fn help_shows_external_subcommand_footer() {
        let (plugins, _) = dummy();
        let help = build_command(&plugins).render_long_help().to_string();
        assert!(help.contains("--list"));
    }

    #[test]
    fn help_lists_quiet_flag() {
        let (plugins, _) = dummy();
        let help = build_command(&plugins).render_long_help().to_string();
        assert!(help.contains("--quiet"));
        assert!(help.contains("Suppress informational command output"));
    }

    #[test]
    fn version_is_workspace_version() {
        let (plugins, _) = dummy();
        let cmd = build_command(&plugins);
        // The version string starts with the package version and includes
        // extra metadata (commit hash, sdk version).
        let ver = cmd.get_version().unwrap_or("");
        assert!(
            ver.starts_with(env!("CARGO_PKG_VERSION")),
            "version should start with pkg version, got: {ver}"
        );
        assert!(
            ver.contains("soroban-sdk"),
            "version should contain sdk version, got: {ver}"
        );
    }

    #[test]
    fn dispatch_routes_to_plugin() {
        let (plugins, ran) = dummy();
        let matches = build_command(&plugins)
            .try_get_matches_from(["soroban-forge", "dummy", "--flag"])
            .unwrap();
        dispatch(&plugins, &matches).unwrap();
        assert!(ran.load(Ordering::SeqCst));
    }

    #[test]
    fn unknown_subcommand_is_no_longer_a_parse_error() {
        let (plugins, _) = dummy();
        let result = build_command(&plugins).try_get_matches_from(["soroban-forge", "nonexistent"]);
        assert!(
            result.is_ok(),
            "external subcommands are allowed at parse time"
        );
    }

    #[test]
    fn unknown_subcommand_fails_at_dispatch() {
        let (plugins, _) = dummy();
        let matches = build_command(&plugins)
            .try_get_matches_from(["soroban-forge", "nonexistent"])
            .unwrap();
        let result = dispatch(&plugins, &matches);
        assert!(result.is_err());
        assert!(
            result.unwrap_err().to_string().contains("nonexistent"),
            "error should mention the unknown name"
        );
    }

    #[test]
    fn quiet_is_global_after_subcommand() {
        let (plugins, _) = dummy();
        let matches = build_command(&plugins)
            .try_get_matches_from(["soroban-forge", "dummy", "--flag", "--quiet"])
            .unwrap();
        assert!(matches.get_flag("quiet"));
    }

    #[test]
    fn quiet_and_verbose_can_be_combined() {
        let (plugins, _) = dummy();
        let matches = build_command(&plugins)
            .try_get_matches_from(["soroban-forge", "--quiet", "--verbose", "dummy", "--flag"])
            .unwrap();
        assert!(matches.get_flag("quiet"));
        assert_eq!(matches.get_count("verbose"), 1);
    }

    #[test]
    fn verbose_is_repeatable() {
        let (plugins, _) = dummy();
        let matches = build_command(&plugins)
            .try_get_matches_from(["soroban-forge", "-vv", "dummy", "--flag"])
            .unwrap();
        assert_eq!(matches.get_count("verbose"), 2);
    }

    #[test]
    fn yes_is_global_flag() {
        let (plugins, _) = dummy();
        let matches = build_command(&plugins)
            .try_get_matches_from(["soroban-forge", "--yes", "dummy", "--flag"])
            .unwrap();
        assert!(matches.get_flag("yes"));
    }

    #[test]
    fn yes_works_after_subcommand() {
        let (plugins, _) = dummy();
        let matches = build_command(&plugins)
            .try_get_matches_from(["soroban-forge", "dummy", "--flag", "--yes"])
            .unwrap();
        assert!(matches.get_flag("yes"));
    }

    #[test]
    fn timeout_zero_is_rejected_at_dispatch() {
        let (plugins, ran) = dummy();
        let matches = build_command(&plugins)
            .try_get_matches_from(["soroban-forge", "--timeout", "0", "dummy", "--flag"])
            .unwrap();
        let err = dispatch(&plugins, &matches).unwrap_err().to_string();
        assert!(err.contains("--timeout"), "{err}");
        assert!(
            !ran.load(Ordering::SeqCst),
            "plugin must not run with an invalid timeout"
        );
    }

    #[test]
    fn timeout_non_numeric_is_rejected_at_dispatch() {
        let (plugins, _) = dummy();
        let matches = build_command(&plugins)
            .try_get_matches_from(["soroban-forge", "--timeout", "soon", "dummy", "--flag"])
            .unwrap();
        let err = dispatch(&plugins, &matches).unwrap_err().to_string();
        assert!(err.contains("--timeout") && err.contains("soon"), "{err}");
    }

    #[test]
    fn valid_timeout_is_accepted_at_dispatch() {
        let (plugins, ran) = dummy();
        let matches = build_command(&plugins)
            .try_get_matches_from(["soroban-forge", "--timeout", "5", "dummy", "--flag"])
            .unwrap();
        dispatch(&plugins, &matches).unwrap();
        assert!(ran.load(Ordering::SeqCst));
    }

    #[test]
    fn help_lists_powershell_completions() {
        let (plugins, _) = dummy();
        let mut cmd = build_command(&plugins);
        let help = cmd
            .find_subcommand_mut("completions")
            .unwrap()
            .render_long_help()
            .to_string();
        assert!(help.contains("powershell"), "{help}");
        let parsed = build_command(&plugins).try_get_matches_from([
            "soroban-forge",
            "completions",
            "powershell",
        ]);
        assert!(parsed.is_ok());
    }

    #[test]
    fn external_forward_env_maps_global_flags() {
        assert!(external_forward_env(0, false, false, false).is_empty());
        assert_eq!(
            external_forward_env(2, true, true, true),
            vec![
                ("SOROBAN_FORGE_VERBOSE", "1"),
                ("SOROBAN_FORGE_QUIET", "1"),
                ("SOROBAN_FORGE_JSON", "1"),
                ("SOROBAN_FORGE_YES", "1"),
            ]
        );
    }

    #[cfg(unix)]
    #[test]
    fn external_subcommands_exclude_non_executable_files() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let make = |name: &str, mode: u32| {
            let path = dir.path().join(name);
            std::fs::write(&path, "#!/bin/sh\n").unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
        };
        make("soroban-forge-runnable", 0o755);
        make("soroban-forge-notes.txt.bak", 0o644);

        let found = find_external_subcommands_in(dir.path().as_os_str());
        assert_eq!(found, vec!["runnable".to_string()]);
    }

    #[test]
    fn json_is_global_flag() {
        let (plugins, _) = dummy();
        let matches = build_command(&plugins)
            .try_get_matches_from(["soroban-forge", "--json", "dummy", "--flag"])
            .unwrap();
        assert!(matches.get_flag("json"));
    }

    #[test]
    fn env_flag_warns_on_unrecognized_value() {
        let _ = env_logger::builder().is_test(true).try_init();
        std::env::set_var("TEST_FLAG_UNRECOGNIZED", "on");
        assert!(!env_flag("TEST_FLAG_UNRECOGNIZED"));
        std::env::remove_var("TEST_FLAG_UNRECOGNIZED");

        std::env::set_var("TEST_FLAG_YES", "yes");
        assert!(env_flag("TEST_FLAG_YES"));
        std::env::remove_var("TEST_FLAG_YES");

        std::env::set_var("TEST_FLAG_FALSE", "false");
        assert!(!env_flag("TEST_FLAG_FALSE"));
        std::env::remove_var("TEST_FLAG_FALSE");
    }
    #[test]
    fn cli_reference_documents_all_global_options() {
        let docs = include_str!("../../../docs/cli-reference.md");
        let cmd = build_command(&[]);
        for arg in cmd.get_arguments() {
            if arg.is_global_set() {
                let long = arg.get_long().expect("global flag has long name");
                let needle = format!("--{long}");
                assert!(
                    docs.contains(&needle),
                    "docs/cli-reference.md is missing global option `{needle}`"
                );
            }
        }
    }
}
