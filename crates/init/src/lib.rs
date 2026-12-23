//! Initialize soroban-forge in an existing contract project.

use std::path::Path;

use clap::{Arg, ArgAction, ArgMatches, Command};
use serde::Serialize;
use soroban_forge_ci_presets::{ci_init_args, GenerateOptions};
use soroban_forge_core::{ForgeContext, ForgeError, ForgePlugin, Result};

#[derive(Serialize)]
struct ForgeFile {
    project: Project,
}

#[derive(Serialize)]
struct Project {
    name: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    authors: Vec<String>,
}

fn manifest_project(dir: &Path) -> Result<Project> {
    let path = dir.join("Cargo.toml");
    let raw = std::fs::read_to_string(&path).map_err(|err| {
        if err.kind() == std::io::ErrorKind::NotFound {
            ForgeError::InvalidArgument(format!(
                "{} is not an existing Cargo project (Cargo.toml was not found)",
                dir.display()
            ))
        } else {
            ForgeError::io(format!("reading {}", path.display()))(err)
        }
    })?;
    let manifest: toml::Value = toml::from_str(&raw).map_err(|err| ForgeError::Config {
        path: path.clone(),
        message: err.to_string(),
    })?;
    let package = manifest.get("package").and_then(toml::Value::as_table);
    let workspace = manifest.get("workspace").and_then(toml::Value::as_table);
    let workspace_package = workspace
        .and_then(|value| value.get("package"))
        .and_then(toml::Value::as_table);
    let name = package
        .and_then(|value| value.get("name"))
        .and_then(toml::Value::as_str)
        .or_else(|| {
            workspace
                .and_then(|value| value.get("metadata"))
                .and_then(|value| value.get("name"))
                .and_then(toml::Value::as_str)
        })
        .map(ToString::to_string)
        .or_else(|| {
            dir.file_name()
                .map(|name| name.to_string_lossy().into_owned())
        })
        .ok_or_else(|| ForgeError::Config {
            path: path.clone(),
            message: "could not determine project name".into(),
        })?;
    let package_authors = package.and_then(|value| value.get("authors"));
    let inherited_authors = package_authors
        .and_then(toml::Value::as_table)
        .and_then(|value| value.get("workspace"))
        .and_then(toml::Value::as_bool)
        .unwrap_or(false);
    let authors = if inherited_authors {
        workspace_package.and_then(|value| value.get("authors"))
    } else {
        package_authors
    }
    .and_then(toml::Value::as_array)
    .map(|values| {
        values
            .iter()
            .filter_map(toml::Value::as_str)
            .map(ToString::to_string)
            .collect()
    })
    .unwrap_or_default();

    Ok(Project { name, authors })
}

/// Write a new `forge.toml` without changing existing project files.
pub fn initialize(dir: &Path) -> Result<String> {
    let config_path = dir.join("forge.toml");
    if config_path.exists() {
        return Err(ForgeError::AlreadyExists(config_path));
    }

    let project = manifest_project(dir)?;
    let name = project.name.clone();
    let contents = toml::to_string_pretty(&ForgeFile { project })
        .map_err(|err| ForgeError::Other(format!("serializing forge.toml: {err}")))?;
    std::fs::write(&config_path, contents)
        .map_err(ForgeError::io(format!("writing {}", config_path.display())))?;
    Ok(name)
}

/// The `init` subcommand.
pub struct InitPlugin;

impl ForgePlugin for InitPlugin {
    fn name(&self) -> &'static str {
        "init"
    }

    fn command(&self) -> Command {
        Command::new("init")
            .about("Add soroban-forge configuration to an existing contract project")
            .arg(
                Arg::new("tests")
                    .long("tests")
                    .alias("test")
                    .action(ArgAction::SetTrue)
                    .help("Also add the generated test harness"),
            )
            .arg(
                Arg::new("ci")
                    .long("ci")
                    .action(ArgAction::SetTrue)
                    .help("Also add the default GitHub CI workflows"),
            )
            .args(ci_init_args())
    }

    fn run(&self, matches: &ArgMatches, ctx: &ForgeContext) -> Result<()> {
        let dir = matches
            .get_one::<String>("path")
            .map(|path| ctx.cwd.join(path))
            .unwrap_or_else(|| ctx.cwd.clone());

        let project = manifest_project(&dir)?;
        let config_path = dir.join("forge.toml");
        if config_path.exists() {
            return Err(ForgeError::AlreadyExists(config_path));
        }

        let mut test_files = Vec::new();
        if matches.get_flag("tests") {
            let (_, written, _) = soroban_forge_testgen::generate(&dir, false, false)?;
            test_files = written.into_iter().map(ToString::to_string).collect();
        }

        let mut ci_files = Vec::new();
        if matches.get_flag("ci") {
            let step_overrides = match matches.get_one::<String>("template") {
                Some(path) => {
                    let path = ctx.cwd.join(path);
                    let raw = std::fs::read_to_string(&path)
                        .map_err(ForgeError::io(format!("reading {}", path.display())))?;
                    soroban_forge_ci_presets::parse_step_template(&raw)?
                }
                None => Default::default(),
            };
            let options = GenerateOptions {
                deploy: matches.get_flag("deploy"),
                security_scan: matches.get_flag("security-scan"),
                coverage: matches.get_flag("coverage"),
                actionlint: matches.get_flag("actionlint"),
                healthcheck: matches.get_flag("healthcheck"),
                matrix: matches.get_flag("matrix"),
                stale: matches.get_flag("stale"),
                dependabot: matches.get_flag("dependabot"),
                msrv: matches.get_one::<String>("msrv").cloned(),
                max_size: matches.get_one::<u64>("max-size").copied(),
                step_overrides,
                ..Default::default()
            };
            let providers = soroban_forge_ci_presets::parse_providers(
                matches
                    .get_one::<String>("provider")
                    .expect("default provider"),
            )?;
            for provider in providers {
                let result = if matches.get_flag("remove") {
                    soroban_forge_ci_presets::remove(&dir, &provider, matches.get_flag("force"))
                } else {
                    soroban_forge_ci_presets::generate(
                        &dir,
                        &provider,
                        &project.name,
                        options.deploy,
                        matches.get_flag("release"),
                        &options,
                        matches.get_flag("force"),
                        matches.get_flag("diff"),
                    )
                };
                match result {
                    Ok(files) => ci_files.extend(files),
                    Err(error) => {
                        for file in test_files.iter().chain(ci_files.iter()) {
                            let _ = std::fs::remove_file(dir.join(file));
                        }
                        return Err(error);
                    }
                }
            }
        }

        let project_name = initialize(&dir)?;
        log::info!("initialized soroban-forge in {}", dir.display());
        if ctx.json {
            let report = serde_json::json!({
                "project_name": project_name,
                "config": "forge.toml",
                "test_files": test_files,
                "ci_files": ci_files,
            });
            println!("{}", serde_json::to_string_pretty(&report).unwrap());
        } else if !ctx.quiet {
            println!("initialized soroban-forge in {}", dir.display());
            println!("  forge.toml");
            for path in test_files.iter().chain(ci_files.iter()) {
                println!("  {path}");
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use soroban_forge_ci_presets::CiPresetsPlugin;
    use std::collections::BTreeSet;

    #[test]
    fn initializes_an_existing_crate_without_rewriting_its_manifest() {
        let dir = tempfile::tempdir().unwrap();
        let manifest = "[package]\nname = \"existing-contract\"\nversion = \"0.1.0\"\nauthors = [\"A Developer\"]\n";
        std::fs::write(dir.path().join("Cargo.toml"), manifest).unwrap();

        assert_eq!(initialize(dir.path()).unwrap(), "existing-contract");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("Cargo.toml")).unwrap(),
            manifest
        );
        let config = std::fs::read_to_string(dir.path().join("forge.toml")).unwrap();
        assert!(config.contains("name = \"existing-contract\""));
        assert!(config.contains("authors = [\"A Developer\"]"));
    }

    #[test]
    fn refuses_to_overwrite_an_existing_config() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("Cargo.toml"),
            "[package]\nname = \"existing-contract\"\n",
        )
        .unwrap();
        std::fs::write(dir.path().join("forge.toml"), "keep = \"me\"\n").unwrap();

        assert!(matches!(
            initialize(dir.path()),
            Err(ForgeError::AlreadyExists(_))
        ));
        assert_eq!(
            std::fs::read_to_string(dir.path().join("forge.toml")).unwrap(),
            "keep = \"me\"\n"
        );
    }

    #[test]
    fn init_ci_accepts_the_same_arguments_as_ci_init() {
        let mut ci_command = CiPresetsPlugin.command();
        ci_command.build();
        let ci_args: BTreeSet<_> = ci_command
            .get_arguments()
            .map(|arg| arg.get_id().as_str().to_owned())
            .collect();
        let mut init_command = InitPlugin.command();
        init_command.build();
        let init_args: BTreeSet<_> = init_command
            .get_arguments()
            .map(|arg| arg.get_id().as_str().to_owned())
            .collect();
        assert!(
            ci_args.is_subset(&init_args),
            "init --ci is missing ci-init arguments: {:?}",
            ci_args.difference(&init_args).collect::<Vec<_>>()
        );

        let matches = InitPlugin
            .command()
            .try_get_matches_from(["init", "--ci", "--release", "--diff", "--remove"])
            .unwrap();
        assert!(matches.get_flag("release"));
        assert!(matches.get_flag("diff"));
        assert!(matches.get_flag("remove"));
    }
}
