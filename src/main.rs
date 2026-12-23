use clap::{ArgMatches, Command};
use soroban_forge_bindings_py::BindingsPyPlugin;
use soroban_forge_bindings_ts::BindingsTsPlugin;
use soroban_forge_core::{ForgeContext, ForgePlugin, Result};

/// The top-level `bindings` command: `bindings ts` and `bindings python`.
///
/// Lives here rather than in either generator crate because a top-level
/// name maps to exactly one plugin, and the generator crates must not depend
/// on each other. This crate depends on both, so it can mount both.
struct BindingsPlugin;

impl ForgePlugin for BindingsPlugin {
    fn name(&self) -> &'static str {
        "bindings"
    }

    fn command(&self) -> Command {
        BindingsTsPlugin
            .command()
            .subcommand(BindingsPyPlugin::python_subcommand())
    }

    fn run(&self, matches: &ArgMatches, ctx: &ForgeContext) -> Result<()> {
        match matches.subcommand() {
            Some(("python", sub)) => BindingsPyPlugin.run(sub, ctx),
            _ => BindingsTsPlugin.run(matches, ctx),
        }
    }
}

fn main() {
    // `println!`/`print!` panic when stdout is closed early (e.g. piping into
    // `head`). Catch that panic and exit quietly with the conventional
    // broken-pipe status instead of dumping a panic message.
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if soroban_forge_core::cli::is_broken_pipe(info.payload()) {
            std::process::exit(soroban_forge_core::cli::BROKEN_PIPE_EXIT_CODE);
        }
        default_hook(info);
    }));

    let plugins: Vec<Box<dyn ForgePlugin>> = vec![
        Box::new(soroban_forge_core::ConfigPlugin),
        Box::new(soroban_forge_init::InitPlugin),
        Box::new(soroban_forge_scaffold::ScaffoldPlugin),
        Box::new(soroban_forge_testgen::TestgenPlugin),
        Box::new(soroban_forge_ci_presets::CiPresetsPlugin),
        Box::new(soroban_forge_doctor::DoctorPlugin),
        Box::new(BindingsPlugin),
        Box::new(BindingsPyPlugin),
        Box::new(soroban_forge_templates::TemplatesPlugin),
        Box::new(soroban_forge_spec::SpecPlugin),
        Box::new(soroban_forge_verify::VerifyPlugin),
        Box::new(soroban_forge_identity::IdentityPlugin),
        Box::new(soroban_forge_deploy::DeployPlugin),
        Box::new(soroban_forge_invoke::InvokePlugin),
        Box::new(soroban_forge_network::NetworkPlugin),
        Box::new(soroban_forge_optimize::OptimizePlugin),
    ];

    let raw_args: Vec<String> = std::env::args().collect();

    // Intercept `completions <shell>` before full dispatch so we have access
    // to the complete clap `Command` tree (needed by clap_complete::generate).
    // Global flags may precede the subcommand (`-q completions bash`,
    // `--color never completions bash`), so locate it after skipping them.
    if let Some(idx) = shortcut_index(&raw_args, "completions") {
        use clap_complete::{generate, shells};

        let mut cmd = soroban_forge_core::cli::build_command(&plugins);
        // A missing shell is a usage error, not an unknown shell: show the
        // completions usage (which lists the supported shells) instead of
        // falling through to `unknown shell ```.
        let Some(shell_arg) = first_positional(&raw_args, idx + 1)
            .and_then(|i| raw_args.get(i))
            .map(String::as_str)
        else {
            if let Some(completions) = cmd.find_subcommand_mut("completions") {
                let _ = completions.write_help(&mut std::io::stderr());
                eprintln!();
            } else {
                eprintln!("Usage: soroban-forge completions <SHELL>");
                eprintln!("Supported shells: bash, zsh, fish, powershell");
            }
            std::process::exit(2);
        };
        let mut stdout = std::io::stdout();
        match shell_arg {
            "bash" => generate(shells::Bash, &mut cmd, "soroban-forge", &mut stdout),
            "zsh" => generate(shells::Zsh, &mut cmd, "soroban-forge", &mut stdout),
            "fish" => generate(shells::Fish, &mut cmd, "soroban-forge", &mut stdout),
            "powershell" => generate(shells::PowerShell, &mut cmd, "soroban-forge", &mut stdout),
            other => {
                eprintln!(
                    "error: unknown shell `{other}` — supported: bash, zsh, fish, powershell"
                );
                std::process::exit(1);
            }
        }
        return;
    }

    // Sniff the --offline flag and the forge.toml update_check setting before
    // full argument parsing so we can spawn the background check early.  We
    // read the raw args directly here to avoid duplicating clap parsing.
    let offline = raw_args.iter().any(|a| a == "--offline");
    let update_check_enabled = update_check_enabled_from_env_and_config();

    // Spawn the background version-check thread. It returns immediately.
    let update_handle = soroban_forge_update_check::spawn(offline, update_check_enabled);
    // Intercept `man [--out-dir DIR]` to generate man pages via clap_mangen.
    // As with `completions`, global flags may come first
    // (`--color never man`).
    if shortcut_index(&raw_args, "man").is_some() {
        let cmd = soroban_forge_core::cli::build_command(&plugins);
        let matches = cmd.clone().get_matches_from(&raw_args);
        let out_dir = matches
            .subcommand_matches("man")
            .expect("man subcommand was selected")
            .get_one::<String>("out-dir")
            .expect("man output directory has a default");

        let out_path = std::path::Path::new(out_dir);
        if !out_path.exists() {
            if let Err(e) = std::fs::create_dir_all(out_path) {
                eprintln!("error: cannot create output directory `{out_dir}`: {e}");
                std::process::exit(1);
            }
        }

        generate_man_pages(&cmd, out_path);
        return;
    }

    if let Err(err) = soroban_forge_core::run(plugins) {
        eprintln!("error: {err}"); // logged
                                   // Print any pending update hint before exiting with an error.
        soroban_forge_update_check::wait_and_print(update_handle);
        std::process::exit(err.exit_code().into());
    }

    // Print the update hint (if any) after the command has finished.
    soroban_forge_update_check::wait_and_print(update_handle);
}

/// Index of the `completions`/`man` shortcut subcommand in `args`, allowing
/// global flags before it (`soroban-forge -q completions bash`,
/// `soroban-forge --color never man`). Returns `None` when the first
/// positional argument is something else, when a flag we don't recognise
/// comes first (clap reports it), or when `--help`/`-h` appears anywhere —
/// help goes through normal dispatch so clap prints it.
fn shortcut_index(args: &[String], name: &str) -> Option<usize> {
    if args.iter().any(|a| a == "--help" || a == "-h") {
        return None;
    }
    let idx = first_positional(args, 1)?;
    (args[idx] == name).then_some(idx)
}

/// Index of the first positional argument at or after `start`, skipping the
/// global flags defined in `soroban_forge_core::cli::build_command`
/// (including the values of flags that take one, so `--cwd completions`
/// doesn't mistake the directory for the subcommand). `None` if an
/// unrecognised flag, `--`, or the end of `args` comes first.
fn first_positional(args: &[String], start: usize) -> Option<usize> {
    // Global flags that take no value / take a value; keep in sync with
    // `build_command`. `--list`, `--help` and `--version` are deliberately
    // absent: they are handled by normal dispatch, not the shortcuts.
    const BOOL_LONGS: &[&str] = &["--verbose", "--quiet", "--json", "--yes", "--offline"];
    const VALUE_LONGS: &[&str] = &[
        "--log-file",
        "--log-level",
        "--cwd",
        "--color",
        "--timeout",
        "--config",
    ];

    let mut i = start;
    while i < args.len() {
        let arg = args[i].as_str();
        if !arg.starts_with('-') || arg == "-" {
            return Some(i);
        }
        if let Some(long) = arg.strip_prefix("--") {
            let (flag, inline_value) = match long.split_once('=') {
                Some((flag, _)) => (flag, true),
                None => (long, false),
            };
            let flag = format!("--{flag}");
            if BOOL_LONGS.contains(&flag.as_str()) && !inline_value {
                i += 1;
            } else if VALUE_LONGS.contains(&flag.as_str()) {
                // `--color=never` carries its value; `--color never`
                // consumes the next argument.
                i += if inline_value { 1 } else { 2 };
            } else {
                return None;
            }
        } else {
            // Short flags, possibly combined (`-vq`); `-C` takes a value,
            // attached (`-Cdir`) or as the next argument (`-C dir`).
            let mut chars = arg[1..].char_indices();
            let mut consumed_next = false;
            let mut recognised = true;
            for (pos, ch) in &mut chars {
                match ch {
                    'v' | 'q' | 'y' => {}
                    'C' => {
                        consumed_next = pos + ch.len_utf8() == arg.len() - 1;
                        break;
                    }
                    _ => {
                        recognised = false;
                        break;
                    }
                }
            }
            if !recognised {
                return None;
            }
            i += if consumed_next { 2 } else { 1 };
        }
    }
    None
}

/// Check whether the update check should run based on environment variables
/// and the forge.toml `[defaults] update_check` key.
///
/// Environment variable `SOROBAN_FORGE_NO_UPDATE_CHECK=1` is the per-session
/// opt-out; the forge.toml key is the persistent opt-out.  Both are honoured
/// in `soroban_forge_update_check::spawn` as well, but we mirror the config
/// key here so that the binary never needs to parse TOML just to decide
/// whether to even spawn the thread.
fn update_check_enabled_from_env_and_config() -> bool {
    // Per-session env opt-out.
    if std::env::var("SOROBAN_FORGE_NO_UPDATE_CHECK")
        .map(|v| matches!(v.as_str(), "1" | "true" | "yes"))
        .unwrap_or(false)
    {
        return false;
    }
    // Persistent forge.toml opt-out.  We do a best-effort discovery from the
    // current directory; errors (no file, parse failures) default to enabled.
    if let Ok(cwd) = std::env::current_dir() {
        if let Ok(Some(config)) = soroban_forge_core::ForgeConfig::load_from(&cwd) {
            if let Some(false) = config.defaults.update_check {
                return false;
            }
        }
    }
    true
}

/// Generate a man page for `cmd` and, recursively, every subcommand, writing
/// them into `out_dir` as `soroban-forge.1`, `soroban-forge-new.1`, etc.
fn generate_man_pages(cmd: &clap::Command, out_dir: &std::path::Path) {
    let name = cmd.get_name().to_string();
    let filename = format!("{name}.1");
    let path = out_dir.join(&filename);

    let render_res = std::fs::File::create(&path)
        .and_then(|mut f| clap_mangen::Man::new(cmd.clone()).render(&mut f));
    match render_res {
        Ok(()) => println!("wrote {}", path.display()),
        Err(e) => eprintln!("warning: could not write {}: {e}", path.display()),
    }

    for sub in cmd.get_subcommands() {
        // Rename subcommand to include the parent name so the man file is
        // `soroban-forge-new.1` rather than `new.1`.
        let sub_name: &'static str =
            Box::leak(format!("{name}-{}", sub.get_name()).into_boxed_str());
        let renamed = sub.clone().name(sub_name);
        generate_man_pages(&renamed, out_dir);
    }
}

#[cfg(test)]
mod tests {
    use super::shortcut_index;

    fn args(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn shortcut_found_without_global_flags() {
        assert_eq!(
            shortcut_index(
                &args(&["soroban-forge", "completions", "bash"]),
                "completions"
            ),
            Some(1)
        );
        assert_eq!(
            shortcut_index(&args(&["soroban-forge", "man"]), "man"),
            Some(1)
        );
    }

    #[test]
    fn shortcut_found_after_global_flags() {
        // The cases from #887.
        assert_eq!(
            shortcut_index(
                &args(&["soroban-forge", "-q", "completions", "bash"]),
                "completions"
            ),
            Some(2)
        );
        assert_eq!(
            shortcut_index(&args(&["soroban-forge", "--color", "never", "man"]), "man"),
            Some(3)
        );
        // Value flags in `=` and attached-short form, combined shorts.
        assert_eq!(
            shortcut_index(
                &args(&["soroban-forge", "--color=never", "-vq", "man"]),
                "man"
            ),
            Some(3)
        );
        assert_eq!(
            shortcut_index(
                &args(&["soroban-forge", "-C", "some/dir", "completions", "zsh"]),
                "completions"
            ),
            Some(3)
        );
    }

    #[test]
    fn flag_values_are_not_mistaken_for_the_subcommand() {
        assert_eq!(
            shortcut_index(
                &args(&["soroban-forge", "--cwd", "completions", "doctor"]),
                "completions"
            ),
            None
        );
    }

    #[test]
    fn other_subcommands_and_dispatch_flags_do_not_match() {
        assert_eq!(
            shortcut_index(&args(&["soroban-forge", "-q", "doctor"]), "man"),
            None
        );
        assert_eq!(
            shortcut_index(&args(&["soroban-forge", "--list", "man"]), "man"),
            None
        );
        assert_eq!(
            shortcut_index(&args(&["soroban-forge", "--bogus", "man"]), "man"),
            None
        );
        assert_eq!(
            shortcut_index(&args(&["soroban-forge", "-q", "man", "--help"]), "man"),
            None
        );
    }
}
