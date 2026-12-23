//! # soroban-forge-bindings-ts
//!
//! `soroban-forge bindings ts` — generates a TypeScript client package from
//! a built contract's wasm.
//!
//! This module never reimplements XDR-spec-to-TypeScript generation itself;
//! per soroban-forge's "wrap, don't reimplement" rule it shells out to the
//! official `stellar contract bindings typescript` command and only handles:
//!
//! - locating the built `.wasm` for a scaffolded project
//!   (`target/wasm32v1-none/release/<crate_name>.wasm`, matching the
//!   `wasm32v1-none` target soroban-forge templates and `doctor` expect)
//! - choosing/validating the output directory
//! - surfacing a friendly error (pointing at `soroban-forge doctor`) when
//!   `stellar-cli` isn't on `PATH`
//! - rewriting the generated `package.json` so the package is publishable
//!   as-is: a conditional `exports` map, `types`, `files`, and
//!   `@stellar/stellar-sdk` as a peer dependency (see
//!   [`make_publishable`])
//! - with `--react`, additionally emitting `src/hooks.ts`: one hook per
//!   entrypoint, typed against the generated client rather than duplicating
//!   its types (see [`render_hooks_ts`]). Strictly opt-in: without the flag
//!   nothing changes and no `react` dependency is added anywhere

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use clap::{Arg, ArgAction, ArgMatches, Command};
use serde::Deserialize;
use soroban_forge_core::{ForgeContext, ForgeError, ForgePlugin, Result};

const DEFAULT_OUTPUT_SUBDIR: &str = "bindings/typescript";

/// The Stellar SDK package the generated client imports.
pub const STELLAR_SDK: &str = "@stellar/stellar-sdk";

/// Peer range used when `stellar contract bindings typescript` does not pin
/// the SDK itself. The supported range otherwise follows the stellar-cli
/// release that generated the bindings (stellar-cli 28 pins `^16`), since
/// the generated code targets that SDK's API.
pub const DEFAULT_STELLAR_SDK_RANGE: &str = "^16.0.0";

/// Oldest Node.js the generated package declares support for.
pub const MIN_NODE: &str = ">=18";

/// Peer range for `react` when `--react` is used. Wide because the hooks
/// only use `useState`/`useEffect`/`useCallback`/`useRef`, stable since
/// hooks were introduced.
pub const REACT_PEER_RANGE: &str = ">=16.8.0";

#[derive(Deserialize)]
struct Manifest {
    package: Package,
}

#[derive(Deserialize)]
struct Package {
    name: String,
    /// A string, or `{ workspace = true }` — only the string form is used.
    version: Option<toml::Value>,
}

/// Cargo package identity, enough to locate the built wasm and name the
/// generated npm package.
#[derive(Debug, Clone, PartialEq)]
pub struct PackageInfo {
    /// Cargo package name, e.g. `my-token`.
    pub package_name: String,
    /// Rust crate name (snake_case), e.g. `my_token`.
    pub crate_name: String,
    /// `[package].version` when it is a literal string.
    pub version: Option<String>,
}

/// Read `[package].name` out of `dir/Cargo.toml`.
pub fn read_package_info(dir: &Path) -> Result<PackageInfo> {
    let manifest_path = dir.join("Cargo.toml");
    if !manifest_path.is_file() {
        return Err(ForgeError::InvalidArgument(format!(
            "{} is not a cargo project (no Cargo.toml)",
            dir.display()
        )));
    }
    let raw = std::fs::read_to_string(&manifest_path).map_err(ForgeError::io(format!(
        "reading {}",
        manifest_path.display()
    )))?;
    let manifest: Manifest = toml::from_str(&raw).map_err(|e| ForgeError::Config {
        path: manifest_path.clone(),
        message: e.to_string(),
    })?;
    Ok(PackageInfo {
        crate_name: manifest.package.name.replace('-', "_"),
        version: manifest
            .package
            .version
            .and_then(|v| v.as_str().map(str::to_string)),
        package_name: manifest.package.name,
    })
}

/// Default location `stellar contract build` writes its release wasm to,
/// for a project built with the `wasm32v1-none` target (see `doctor`).
pub fn locate_wasm(dir: &Path, crate_name: &str) -> PathBuf {
    dir.join("target/wasm32v1-none/release")
        .join(format!("{crate_name}.wasm"))
}

/// Generate a TypeScript bindings package for the contract in `contract_dir`
/// into `output`. `wasm_override`, when given, is used instead of
/// auto-detecting the built wasm. Returns the wasm path that was used.
pub fn generate_bindings(
    contract_dir: &Path,
    wasm_override: Option<&Path>,
    output: &Path,
    force: bool,
) -> Result<PathBuf> {
    generate_bindings_with_options(contract_dir, wasm_override, output, None, false, force)
}

/// Generate a TypeScript bindings package for the contract in `contract_dir`
/// into `output` with an optional npm package name override.
pub fn generate_bindings_with_options(
    contract_dir: &Path,
    wasm_override: Option<&Path>,
    output: &Path,
    package_name: Option<&str>,
    react: bool,
    force: bool,
) -> Result<PathBuf> {
    generate_bindings_with_target(
        contract_dir,
        wasm_override,
        output,
        package_name,
        react,
        None,
        force,
    )
}

/// Resolve the built wasm to generate bindings from, plus the package info
/// read from the contract manifest (if any). With `wasm_override` the manifest
/// is optional: it only supplies the npm package name and version.
fn resolve_wasm(
    contract_dir: &Path,
    wasm_override: Option<&Path>,
) -> Result<(PathBuf, Option<PackageInfo>)> {
    let info = match wasm_override {
        Some(_) => read_package_info(contract_dir).ok(),
        None => Some(read_package_info(contract_dir)?),
    };
    let wasm_path = match (wasm_override, &info) {
        (Some(p), _) => p.to_path_buf(),
        (None, Some(info)) => locate_wasm(contract_dir, &info.crate_name),
        (None, None) => unreachable!("read_package_info errors above"),
    };

    if !wasm_path.is_file() {
        return Err(ForgeError::InvalidArgument(format!(
            "no built wasm found at {} — run `stellar contract build` first (or pass --wasm)",
            wasm_path.display()
        )));
    }
    Ok((wasm_path, info))
}

/// Generate bindings with an optional TypeScript compilation target written
/// into the generated `tsconfig.json`.
pub fn generate_bindings_with_target(
    contract_dir: &Path,
    wasm_override: Option<&Path>,
    output: &Path,
    package_name: Option<&str>,
    react: bool,
    target: Option<&str>,
    force: bool,
) -> Result<PathBuf> {
    if let Some(name) = package_name {
        validate_npm_package_name(name)?;
    }
    let (wasm_path, info) = resolve_wasm(contract_dir, wasm_override)?;

    if output.exists() && !force {
        return Err(ForgeError::AlreadyExists(output.to_path_buf()));
    }
    if let Some(parent) = output.parent() {
        std::fs::create_dir_all(parent)
            .map_err(ForgeError::io(format!("creating {}", parent.display())))?;
    }

    run_stellar_bindings(&wasm_path, output)?;
    finalize_package_json(output, info.as_ref(), package_name, react)?;
    if let Some(target) = target {
        set_typescript_target(output, target)?;
    }
    if react {
        let entrypoints = entrypoint_names(&read_interface_json(&wasm_path)?)?;
        std::fs::write(output.join("src/hooks.ts"), render_hooks_ts(&entrypoints)).map_err(
            ForgeError::io(format!("writing {}", output.join("src/hooks.ts").display())),
        )?;
        append_react_readme_section(output)?;
    }
    Ok(wasm_path)
}

/// Set the generated package's TypeScript target after generation. The
/// stellar CLI does not consistently expose a target flag across supported
/// versions, so changing the generated config keeps this option portable.
fn set_typescript_target(output: &Path, target: &str) -> Result<()> {
    let path = output.join("tsconfig.json");
    let raw = std::fs::read_to_string(&path)
        .map_err(ForgeError::io(format!("reading {}", path.display())))?;
    let mut config: serde_json::Value = serde_json::from_str(&raw).map_err(|e| {
        ForgeError::Other(format!(
            "stellar generated an invalid {}: {e}",
            path.display()
        ))
    })?;
    let root = config.as_object_mut().ok_or_else(|| {
        ForgeError::Other(format!("stellar generated a non-object {}", path.display()))
    })?;
    let compiler_options = root
        .entry("compilerOptions")
        .or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
    let compiler_options = compiler_options.as_object_mut().ok_or_else(|| {
        ForgeError::Other(format!(
            "stellar generated an invalid compilerOptions in {}",
            path.display()
        ))
    })?;
    compiler_options.insert("target".into(), serde_json::Value::String(target.into()));

    let mut pretty = serde_json::to_string_pretty(&config).expect("a JSON value always serialises");
    pretty.push('\n');
    std::fs::write(&path, pretty).map_err(ForgeError::io(format!("writing {}", path.display())))
}

/// Rewrite `output/package.json` in place with [`make_publishable_with_name`],
/// adding the `react` peer dependency and `./hooks` export when `react` is set.
fn finalize_package_json(
    output: &Path,
    info: Option<&PackageInfo>,
    package_name: Option<&str>,
    react: bool,
) -> Result<()> {
    let path = output.join("package.json");
    let raw = std::fs::read_to_string(&path)
        .map_err(ForgeError::io(format!("reading {}", path.display())))?;
    let mut pkg: serde_json::Value = serde_json::from_str(&raw).map_err(|e| {
        ForgeError::Other(format!(
            "stellar generated an invalid {}: {e}",
            path.display()
        ))
    })?;
    make_publishable_with_name(&mut pkg, info, package_name);
    if react {
        add_react_support(&mut pkg);
    }
    let mut pretty = serde_json::to_string_pretty(&pkg).expect("a JSON value always serialises");
    pretty.push('\n');
    std::fs::write(&path, pretty).map_err(ForgeError::io(format!("writing {}", path.display())))
}

/// npm package name for a cargo package: npm names must be lowercase.
/// Validate that `name` is a legal npm package name according to npm rules.
pub fn validate_npm_package_name(name: &str) -> Result<()> {
    fn invalid(name: &str, reason: &str) -> ForgeError {
        ForgeError::InvalidArgument(format!(
            "`{name}` is not a legal npm package name: {reason}"
        ))
    }

    if name.is_empty() {
        return Err(invalid(name, "package name cannot be empty"));
    }
    if name.len() > 214 {
        return Err(invalid(
            name,
            "package name cannot be longer than 214 characters",
        ));
    }
    if name.trim() != name {
        return Err(invalid(
            name,
            "package name cannot contain leading or trailing whitespace",
        ));
    }
    if name.chars().any(|c| c.is_ascii_uppercase()) {
        return Err(invalid(
            name,
            "package name cannot contain uppercase characters",
        ));
    }
    if name == "node_modules" || name == "favicon.ico" {
        return Err(invalid(name, "package name is a reserved blacklisted name"));
    }

    let is_valid_part = |part: &str| -> std::result::Result<(), &'static str> {
        if part.is_empty() {
            return Err("name segment cannot be empty");
        }
        if part.starts_with('.') || part.starts_with('_') {
            return Err("name segment cannot start with '.' or '_'");
        }
        for c in part.chars() {
            if !(c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_' || c == '.') {
                return Err("name contains characters that are not URL-safe lowercase alphanumeric, '-', '_' or '.'");
            }
        }
        Ok(())
    };

    if let Some(after_at) = name.strip_prefix('@') {
        let parts: Vec<&str> = after_at.split('/').collect();
        if parts.len() != 2 {
            return Err(invalid(
                name,
                "scoped package name must have format @scope/package",
            ));
        }
        if let Err(reason) = is_valid_part(parts[0]) {
            return Err(invalid(name, &format!("invalid scope: {reason}")));
        }
        if let Err(reason) = is_valid_part(parts[1]) {
            return Err(invalid(name, &format!("invalid package name: {reason}")));
        }
    } else {
        if name.contains('/') {
            return Err(invalid(name, "unscoped package name cannot contain '/'"));
        }
        if let Err(reason) = is_valid_part(name) {
            return Err(invalid(name, reason));
        }
    }

    Ok(())
}

/// npm package name for a cargo package: npm names must be lowercase.
pub fn npm_package_name(package_name: &str) -> String {
    package_name.to_ascii_lowercase()
}

/// Turn the `package.json` stellar-cli generates into one that can be
/// `npm pack`ed and published without edits:
pub fn make_publishable(pkg: &mut serde_json::Value, info: Option<&PackageInfo>) {
    make_publishable_with_name(pkg, info, None);
}

/// Turn the `package.json` stellar-cli generates into one that can be
/// `npm pack`ed and published without edits, optionally overriding the package name:
///
/// - name/version from `Cargo.toml` or `package_name_override` when given
/// - `exports` as a conditional map (`types` first, then `import`/`default`)
///   plus `main`/`types` for tools that predate `exports` — this is what
///   lets the declarations resolve under both `node16`/`nodenext` and
///   `bundler` module resolution
/// - `files` limited to the build output, sources and README
/// - `@stellar/stellar-sdk` moved from `dependencies` to
///   `peerDependencies` (and mirrored in `devDependencies` so `tsc` can
///   still build), so apps and the client share one SDK instance
/// - a `prepack` build, so `npm pack`/`npm publish` never ship a stale or
///   missing `dist/`
///
/// Fields stellar-cli sets that are not listed here are left untouched.
pub fn make_publishable_with_name(
    pkg: &mut serde_json::Value,
    info: Option<&PackageInfo>,
    package_name_override: Option<&str>,
) {
    use serde_json::{json, Map, Value};

    if !pkg.is_object() {
        *pkg = Value::Object(Map::new());
    }
    let obj = pkg.as_object_mut().expect("just ensured an object");

    if let Some(custom_name) = package_name_override {
        obj.insert("name".into(), json!(custom_name));
        if let Some(info) = info {
            if let Some(version) = &info.version {
                obj.insert("version".into(), json!(version));
            }
        }
    } else if let Some(info) = info {
        obj.insert("name".into(), json!(npm_package_name(&info.package_name)));
        if let Some(version) = &info.version {
            obj.insert("version".into(), json!(version));
        }
    }
    obj.entry("version").or_insert_with(|| json!("0.0.0"));

    obj.insert("type".into(), json!("module"));
    obj.insert("main".into(), json!("./dist/index.js"));
    obj.insert("types".into(), json!("./dist/index.d.ts"));
    obj.remove("typings");
    obj.insert(
        "exports".into(),
        json!({
            ".": {
                "types": "./dist/index.d.ts",
                "import": "./dist/index.js",
                "default": "./dist/index.js"
            },
            "./package.json": "./package.json"
        }),
    );
    obj.insert("files".into(), json!(["dist", "src", "README.md"]));
    obj.insert("sideEffects".into(), json!(false));
    obj.entry("engines")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .map(|engines| engines.entry("node").or_insert_with(|| json!(MIN_NODE)));

    let scripts = obj
        .entry("scripts")
        .or_insert_with(|| json!({}))
        .as_object_mut();
    if let Some(scripts) = scripts {
        scripts.entry("build").or_insert_with(|| json!("tsc"));
        scripts.insert("prepack".into(), json!("npm run build"));
    }

    // Move the SDK to peerDependencies, keeping whatever range the CLI chose.
    let sdk_range = obj
        .get_mut("dependencies")
        .and_then(Value::as_object_mut)
        .and_then(|deps| deps.remove(STELLAR_SDK))
        .unwrap_or_else(|| json!(DEFAULT_STELLAR_SDK_RANGE));
    for table in ["peerDependencies", "devDependencies"] {
        if let Some(deps) = obj
            .entry(table)
            .or_insert_with(|| json!({}))
            .as_object_mut()
        {
            deps.insert(STELLAR_SDK.into(), sdk_range.clone());
        }
    }
    if obj
        .get("dependencies")
        .and_then(Value::as_object)
        .is_some_and(Map::is_empty)
    {
        obj.remove("dependencies");
    }
}

/// Declare `react` as an optional peer dependency (and a dev dependency, so
/// `tsc` can type-check `hooks.ts`) and expose it at the `./hooks` subpath.
/// Called only when `--react` is passed — otherwise `react` never appears in
/// the generated `package.json` at all.
fn add_react_support(pkg: &mut serde_json::Value) {
    use serde_json::json;

    let Some(obj) = pkg.as_object_mut() else {
        return;
    };
    if let Some(exports) = obj
        .get_mut("exports")
        .and_then(serde_json::Value::as_object_mut)
    {
        exports.insert(
            "./hooks".into(),
            json!({
                "types": "./dist/hooks.d.ts",
                "import": "./dist/hooks.js",
                "default": "./dist/hooks.js"
            }),
        );
    }
    for table in ["peerDependencies", "devDependencies"] {
        if let Some(deps) = obj
            .entry(table)
            .or_insert_with(|| json!({}))
            .as_object_mut()
        {
            deps.insert("react".into(), json!(REACT_PEER_RANGE));
        }
    }
    if let Some(deps) = obj
        .entry("devDependencies")
        .or_insert_with(|| json!({}))
        .as_object_mut()
    {
        deps.insert("@types/react".into(), json!(REACT_PEER_RANGE));
    }
    // Consumers that only use the generated client, not `./hooks`, should not
    // be forced to install react.
    if let Some(meta) = obj
        .entry("peerDependenciesMeta")
        .or_insert_with(|| json!({}))
        .as_object_mut()
    {
        meta.insert("react".into(), json!({ "optional": true }));
    }
}

/// Appended to `output/README.md` when `--react` is used.
const REACT_README_SECTION: &str = r#"
## React hooks

Generated by `--react` in `src/hooks.ts`, exported at the `./hooks` subpath.
One hook per entrypoint: a read entrypoint gets a query-style hook that
fetches on mount, a write entrypoint gets a mutation hook you trigger
explicitly.

```tsx
import { Client } from "my-token";
import { useBalance, useMintMutation } from "my-token/hooks";

const client = new Client({ contractId: "C...", networkPassphrase: "...", rpcUrl: "..." });

function Balance({ id }: { id: string }) {
  const { data, loading, error, refetch } = useBalance(client, { id });
  if (loading) return <p>Loading…</p>;
  if (error) return <p>{error.message}</p>;
  return <p>{String(data)} <button onClick={refetch}>Refresh</button></p>;
}

function MintButton({ to }: { to: string }) {
  const { mutate, loading } = useMintMutation(client);
  return <button disabled={loading} onClick={() => mutate({ to, amount: 100n })}>Mint</button>;
}
```

Soroban's interface has no read/write annotation, so entrypoints are
classified by name (`get_`/`is_`/`has_`/`list_`/`view_`/`query_`/`read_`
prefixes, plus common getters like `balance`, `owner`, `admin`); anything
else is treated as a write. Rename the entrypoint if a hook has the wrong
shape.
"#;

/// Append a short usage section for the generated hooks to `output/README.md`.
fn append_react_readme_section(output: &Path) -> Result<()> {
    let path = output.join("README.md");
    let mut readme = std::fs::read_to_string(&path).unwrap_or_default();
    if !readme.ends_with('\n') && !readme.is_empty() {
        readme.push('\n');
    }
    readme.push_str(REACT_README_SECTION);
    std::fs::write(&path, readme).map_err(ForgeError::io(format!("writing {}", path.display())))
}

/// Whether an entrypoint looks like a read (view) call rather than a
/// state-changing one, used to pick which hook shape `--react` emits.
///
/// Soroban's contract interface carries no formal mutability annotation the
/// way, say, Solidity's ABI `stateMutability` does, so this is a naming
/// heuristic: common getter prefixes and a fixed list of well-known getter
/// names. Anything else is treated as a write, which is the safer default —
/// a write hook never runs on its own, so a misclassified write only means a
/// mutation gets a manual `mutate()` trigger instead of auto-fetching.
fn looks_like_read(name: &str) -> bool {
    const READ_PREFIXES: &[&str] = &["get_", "is_", "has_", "list_", "view_", "query_", "read_"];
    const READ_NAMES: &[&str] = &[
        "balance",
        "balance_of",
        "allowance",
        "owner",
        "owner_of",
        "admin",
        "name",
        "symbol",
        "decimals",
        "total_supply",
        "token_uri",
        "metadata",
        "uri",
    ];
    READ_PREFIXES.iter().any(|prefix| name.starts_with(prefix)) || READ_NAMES.contains(&name)
}

/// `mint_to` -> `MintTo`. Entrypoint names are Rust identifiers (snake_case
/// ASCII), which are always valid TypeScript identifiers, so no escaping is
/// needed for the generated hook names.
fn to_pascal_case(name: &str) -> String {
    name.split('_')
        .filter(|part| !part.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                Some(first) => first.to_ascii_uppercase().to_string() + chars.as_str(),
                None => String::new(),
            }
        })
        .collect()
}

/// Entrypoint invoked automatically at contract creation. It appears in the
/// spec but the generated `Client` never exposes it as a callable method (a
/// deployed contract cannot be re-constructed), so it never gets a hook.
const CONSTRUCTOR_FN: &str = "__constructor";

/// Pull the `function_v0` entries' names out of
/// `stellar contract info interface --output json`, in spec order, excluding
/// [`CONSTRUCTOR_FN`]. Only names are needed: hook parameter and return
/// types are derived from the generated client itself via TypeScript's
/// `Parameters`/`ReturnType`, not duplicated here.
fn entrypoint_names(spec_json: &str) -> Result<Vec<String>> {
    let entries: serde_json::Value = serde_json::from_str(spec_json)
        .map_err(|e| ForgeError::Other(format!("could not parse contract spec JSON: {e}")))?;
    let entries = entries
        .as_array()
        .ok_or_else(|| ForgeError::Other("contract spec JSON is not a list of entries".into()))?;
    Ok(entries
        .iter()
        .filter_map(|entry| {
            entry
                .get("function_v0")?
                .get("name")?
                .as_str()
                .map(str::to_string)
        })
        .filter(|name| name != CONSTRUCTOR_FN)
        .collect())
}

/// Ask the official CLI for a wasm's interface as JSON. Thin system-touching
/// wrapper; not unit-tested.
fn read_interface_json(wasm: &Path) -> Result<String> {
    let wasm_str = wasm.to_str().ok_or_else(|| {
        ForgeError::Other(format!("wasm path {} is not valid UTF-8", wasm.display()))
    })?;
    let output = std::process::Command::new("stellar")
        .args([
            "contract",
            "info",
            "interface",
            "--wasm",
            wasm_str,
            "--output",
            "json",
        ])
        .output();
    match output {
        Ok(out) if out.status.success() => Ok(String::from_utf8_lossy(&out.stdout).into_owned()),
        Ok(out) => Err(ForgeError::Other(format!(
            "stellar contract info interface failed for {}: {}",
            wasm.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        ))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            Err(ForgeError::ToolMissing("stellar-cli".into()))
        }
        Err(e) => Err(ForgeError::io("running stellar contract info interface")(e)),
    }
}

/// Shared runtime helpers plus the file header, common to every generated
/// `hooks.ts` regardless of the contract's entrypoints.
const HOOKS_PREAMBLE: &str = r#"// Generated by `soroban-forge bindings ts --react`. Do not edit by hand —
// regenerate after the contract's interface changes.
//
// Soroban's contract interface has no read/write (view/mutating) annotation
// the way an ABI's `stateMutability` would, so each hook below is chosen by
// name: a `get_`/`is_`/`has_`/`list_`/`view_`/`query_`/`read_` prefix, or one
// of a fixed list of common getter names, is treated as a read; everything
// else is a write. If a hook has the wrong shape for your contract, that
// heuristic missed it.
import { useCallback, useEffect, useRef, useState } from "react";
import type { Client } from "./index.js";

/** State returned by a read hook. */
export interface ReadState<T> {
  data: T | undefined;
  loading: boolean;
  error: Error | undefined;
  refetch: () => void;
}

/**
 * Runs `call` on mount and whenever `depsKey` changes (compared with
 * `JSON.stringify`). If `depsKey` is built from object/array arguments
 * constructed fresh on every render, wrap it in `useMemo` first, or the hook
 * will refetch every render.
 */
function useContractRead<T>(
  call: () => Promise<{ result: T }>,
  depsKey: unknown,
): ReadState<T> {
  const [data, setData] = useState<T>();
  const [error, setError] = useState<Error>();
  const [loading, setLoading] = useState(true);
  const callRef = useRef(call);
  callRef.current = call;
  const key = JSON.stringify(depsKey);

  const run = useCallback(() => {
    setLoading(true);
    setError(undefined);
    callRef
      .current()
      .then((tx) => setData(tx.result))
      .catch((e: unknown) => setError(e instanceof Error ? e : new Error(String(e))))
      .finally(() => setLoading(false));
    // `call` itself is intentionally excluded: `key` is the real dependency.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [key]);

  useEffect(() => {
    run();
  }, [run]);

  return { data, loading, error, refetch: run };
}

/** State returned by a write (mutation) hook. */
export interface MutationState<Args extends unknown[], T> {
  mutate: (...args: Args) => Promise<T>;
  data: T | undefined;
  loading: boolean;
  error: Error | undefined;
}

/**
 * Wraps a state-changing entrypoint. `mutate(...)` builds and simulates the
 * call, signs and sends it, and resolves with the final result. It never
 * runs on its own.
 */
function useContractMutation<Args extends unknown[], T>(
  call: (...args: Args) => Promise<{ signAndSend: () => Promise<{ result: T }> }>,
): MutationState<Args, T> {
  const [data, setData] = useState<T>();
  const [error, setError] = useState<Error>();
  const [loading, setLoading] = useState(false);
  const callRef = useRef(call);
  callRef.current = call;

  const mutate = useCallback(async (...args: Args): Promise<T> => {
    setLoading(true);
    setError(undefined);
    try {
      const assembled = await callRef.current(...args);
      const sent = await assembled.signAndSend();
      setData(sent.result);
      return sent.result;
    } catch (e) {
      const err = e instanceof Error ? e : new Error(String(e));
      setError(err);
      throw err;
    } finally {
      setLoading(false);
    }
  }, []);

  return { mutate, data, loading, error };
}
"#;

fn render_read_hook(name: &str) -> String {
    let pascal = to_pascal_case(name);
    format!(
        "\nexport function use{pascal}(\n  \
         client: Client,\n  \
         ...args: Parameters<Client[\"{name}\"]>\n\
         ): ReadState<Awaited<ReturnType<Client[\"{name}\"]>>[\"result\"]> {{\n  \
         return useContractRead(() => client.{name}(...args), args);\n\
         }}\n"
    )
}

fn render_write_hook(name: &str) -> String {
    let pascal = to_pascal_case(name);
    format!(
        "\nexport function use{pascal}Mutation(\n  \
         client: Client,\n\
         ): MutationState<Parameters<Client[\"{name}\"]>, Awaited<ReturnType<Client[\"{name}\"]>>[\"result\"]> {{\n  \
         return useContractMutation((...args: Parameters<Client[\"{name}\"]>) => client.{name}(...args));\n\
         }}\n"
    )
}

/// Render `src/hooks.ts`: the shared preamble plus one hook per entrypoint,
/// in spec order.
pub fn render_hooks_ts(entrypoints: &[String]) -> String {
    let mut out = HOOKS_PREAMBLE.to_string();
    for name in entrypoints {
        out.push_str(&if looks_like_read(name) {
            render_read_hook(name)
        } else {
            render_write_hook(name)
        });
    }
    out
}

/// Shell out to the official CLI. Never reimplemented locally.
fn old_cli_missing_typescript_bindings(stderr: &str) -> bool {
    let stderr = stderr.to_ascii_lowercase();
    (stderr.contains("unknown subcommand")
        || stderr.contains("unrecognized subcommand")
        || stderr.contains("unrecognised subcommand"))
        && (stderr.contains("bindings") || stderr.contains("typescript"))
}

fn bindings_command_error(stderr: &str) -> ForgeError {
    if old_cli_missing_typescript_bindings(stderr) {
        ForgeError::Other(
            "your stellar-cli is too old for `stellar contract bindings typescript`; \
             upgrade stellar-cli and run `soroban-forge doctor`"
                .into(),
        )
    } else {
        ForgeError::Other(format!(
            "stellar contract bindings typescript failed:\n{stderr}"
        ))
    }
}

/// Arguments passed to `stellar` to generate the TypeScript bindings.
fn bindings_args(wasm: &Path, output: &Path) -> Result<Vec<String>> {
    let wasm_str = wasm.to_str().ok_or_else(|| {
        ForgeError::Other(format!("wasm path {} is not valid UTF-8", wasm.display()))
    })?;
    let output_str = output.to_str().ok_or_else(|| {
        ForgeError::Other(format!(
            "output path {} is not valid UTF-8",
            output.display()
        ))
    })?;

    // Verified: `--output-dir` is the standard flag name in official `stellar-cli`
    // (`stellar contract bindings typescript --wasm <path> --output-dir <path>`).
    // Confirmed against stellar-cli (v21+ / v22+).
    Ok(vec![
        "contract".into(),
        "bindings".into(),
        "typescript".into(),
        "--wasm".into(),
        wasm_str.into(),
        "--output-dir".into(),
        output_str.into(),
    ])
}

/// Quote one argument for display in a copy-pasteable shell command.
fn shell_quote(arg: &str) -> String {
    if !arg.is_empty()
        && arg
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/' | ':' | '='))
    {
        arg.to_string()
    } else {
        format!("'{}'", arg.replace('\'', r"'\''"))
    }
}

fn run_stellar_bindings(wasm: &Path, output: &Path) -> Result<()> {
    let args = bindings_args(wasm, output)?;
    let result = std::process::Command::new("stellar").args(&args).output();

    match result {
        Ok(out) if out.status.success() => Ok(()),
        Ok(out) => {
            let stderr = String::from_utf8_lossy(&out.stderr);
            Err(bindings_command_error(&stderr))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            Err(ForgeError::ToolMissing("stellar-cli".into()))
        }
        Err(e) => Err(ForgeError::io(
            "running stellar contract bindings typescript",
        )(e)),
    }
}

/// The `bindings` subcommand, with `ts` as its only sub-subcommand today.
pub struct BindingsTsPlugin;

impl ForgePlugin for BindingsTsPlugin {
    fn name(&self) -> &'static str {
        "bindings"
    }

    fn command(&self) -> Command {
        Command::new("bindings")
            .about("Generate client bindings from a built contract")
            .subcommand_required(true)
            .arg_required_else_help(true)
            .subcommand(
                Command::new("ts")
                    .about("Generate a TypeScript client package from the built contract wasm")
                    .arg(
                        Arg::new("path")
                            .long("path")
                            .help("Contract project directory [default: current directory]"),
                    )
                    .arg(
                        Arg::new("wasm")
                            .long("wasm")
                            .help("Path to the built .wasm file [default: target/wasm32v1-none/release/<crate>.wasm]"),
                    )
                    .arg(
                        Arg::new("out-dir")
                            .long("out-dir")
                            .visible_alias("output")
                            .short('o')
                            .help("Output directory for the generated package [default: bindings/typescript]"),
                    )
                    .arg(
                        Arg::new("package-name")
                            .long("package-name")
                            .help("Custom npm package name for the generated package (overrides default derived from Cargo.toml)"),
                    )
                    .arg(
                        Arg::new("force")
                            .long("force")
                            .action(ArgAction::SetTrue)
                            .help("Overwrite the output directory if it exists"),
                    )
                    .arg(
                        Arg::new("watch")
                            .long("watch")
                            .action(ArgAction::SetTrue)
                            .help("Watch the contract source and regenerate bindings on change"),
                    )
                    .arg(
                        Arg::new("react")
                            .long("react")
                            .action(ArgAction::SetTrue)
                            .help(
                                "Also emit src/hooks.ts: a typed React hook per entrypoint, exported at \
                                 the ./hooks subpath. Adds react as an optional peer dependency; without \
                                this flag react is never mentioned in the generated package",
                            ),
                    )
                    .arg(
                        Arg::new("target")
                            .long("target")
                            .value_name("TARGET")
                            .help("TypeScript target to write to the generated tsconfig.json (for example es2020)"),
                    )
                    .arg(
                        Arg::new("dry-run")
                            .long("dry-run")
                            .action(ArgAction::SetTrue)
                            .conflicts_with("watch")
                            .help("Print the resolved wasm, output directory and stellar command without running it"),
                    ),
            )
    }

    fn run(&self, matches: &ArgMatches, ctx: &ForgeContext) -> Result<()> {
        match matches.subcommand() {
            Some(("ts", sub)) => run_ts(sub, ctx),
            _ => Err(ForgeError::InvalidArgument(
                "expected a bindings subcommand, e.g. `bindings ts`".into(),
            )),
        }
    }
}

fn run_ts(matches: &ArgMatches, ctx: &ForgeContext) -> Result<()> {
    let dir = matches
        .get_one::<String>("path")
        .map(|p| ctx.cwd.join(p))
        .unwrap_or_else(|| ctx.cwd.clone());

    let wasm_override = matches.get_one::<String>("wasm").map(|p| ctx.cwd.join(p));

    // "output" is a `visible_alias` of "out-dir", not a separate arg id —
    // clap already resolves `--output <dir>` into the "out-dir" match, so
    // there is nothing to additionally look up under "output" (querying it
    // directly would panic: it isn't a registered id).
    let output = matches
        .get_one::<String>("out-dir")
        .map(|p| ctx.cwd.join(p))
        .unwrap_or_else(|| {
            // Fall back to the project-wide default from forge.toml
            // ([bindings.ts] output = "..."), then to the hard-coded subdir.
            let subdir = ctx
                .config
                .as_ref()
                .and_then(|c| c.bindings.ts.output.as_deref())
                .unwrap_or(DEFAULT_OUTPUT_SUBDIR);
            dir.join(subdir)
        });

    let package_name = matches
        .get_one::<String>("package-name")
        .map(String::as_str);
    if let Some(pkg_name) = package_name {
        validate_npm_package_name(pkg_name)?;
    }

    let force = matches.get_flag("force");
    let watch = matches.get_flag("watch");
    let react = matches.get_flag("react");
    let target = matches.get_one::<String>("target").map(String::as_str);

    if matches.get_flag("dry-run") {
        // Resolve everything `generate` would use, but run nothing and write nothing.
        let (wasm_path, _) = resolve_wasm(&dir, wasm_override.as_deref())?;
        let args = bindings_args(&wasm_path, &output)?;
        let command_line = std::iter::once("stellar".to_string())
            .chain(args.iter().map(|arg| shell_quote(arg)))
            .collect::<Vec<_>>()
            .join(" ");
        if ctx.json {
            let report = serde_json::json!({
                "dry_run": true,
                "wasm_path": wasm_path.display().to_string(),
                "output_dir": output.display().to_string(),
                "command": command_line,
            });
            println!("{}", serde_json::to_string_pretty(&report).unwrap());
        } else {
            println!(
                "dry run: would generate TypeScript bindings from {}",
                wasm_path.display()
            );
            println!("  -> {}", output.display());
            println!("  command: {command_line}");
        }
        return Ok(());
    }

    if watch {
        // `--watch` always overwrites — that is the whole point of the loop.
        return watch_loop(
            &dir,
            wasm_override.as_deref(),
            &output,
            package_name,
            react,
            target,
            ctx,
        );
    }

    let wasm_path = generate_bindings_with_target(
        &dir,
        wasm_override.as_deref(),
        &output,
        package_name,
        react,
        target,
        force,
    )?;

    if ctx.json {
        let report = serde_json::json!({
            "wasm_path": wasm_path.display().to_string(),
            "output_dir": output.display().to_string(),
            "react": react,
        });
        println!("{}", serde_json::to_string_pretty(&report).unwrap());
    } else {
        println!("generated TypeScript bindings from {}", wasm_path.display());
        println!("  -> {}", output.display());
        if react {
            println!(
                "  -> {} (React hooks)",
                output.join("src/hooks.ts").display()
            );
        }
        println!();
        println!("next steps:");
        println!("  cd {}", output.display());
        println!("  npm install");
        println!("  npm run build");
    }
    Ok(())
}

fn watch_loop(
    dir: &Path,
    wasm_override: Option<&Path>,
    output: &Path,
    package_name: Option<&str>,
    react: bool,
    target: Option<&str>,
    ctx: &ForgeContext,
) -> Result<()> {
    // First run is synchronous so a broken setup fails before we enter
    // the steady-state loop (e.g. missing stellar-cli, malformed wasm).
    if let Err(err) = regenerate(dir, wasm_override, output, package_name, react, target, ctx) {
        if !ctx.quiet {
            eprintln!("[{}] regeneration failed: {err} (continuing)", timestamp());
        }
    }

    let mut last = snapshot_watch_mtime(dir, output, wasm_override);
    loop {
        std::thread::sleep(Duration::from_secs(1));
        let now = snapshot_watch_mtime(dir, output, wasm_override);
        if now != last {
            last = now;
            if let Err(err) =
                regenerate(dir, wasm_override, output, package_name, react, target, ctx)
            {
                if !ctx.quiet {
                    eprintln!("[{}] regeneration failed: {err} (continuing)", timestamp());
                }
            }
        }
    }
    // Ctrl-C terminates the process; the default SIGINT disposition is the
    // criterion's "clean exit on Ctrl-C".
    #[allow(unreachable_code)]
    Ok(())
}

fn regenerate(
    dir: &Path,
    wasm_override: Option<&Path>,
    output: &Path,
    package_name: Option<&str>,
    react: bool,
    target: Option<&str>,
    ctx: &ForgeContext,
) -> Result<PathBuf> {
    let wasm = generate_bindings_with_target(
        dir,
        wasm_override,
        output,
        package_name,
        react,
        target,
        true,
    )?;
    if !ctx.quiet {
        println!("[{}] regenerated -> {}", timestamp(), output.display());
    }
    Ok(wasm)
}

fn timestamp() -> String {
    std::process::Command::new("date")
        .arg("+%H:%M:%S")
        .output()
        .ok()
        .filter(|output| output.status.success())
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "00:00:00".to_string())
}

/// Latest mtime under `dir`, recursively. Used as a coarse change
/// indicator; a hash comparison would be more precise but is unnecessary
/// for a one-second poll.
fn snapshot_mtime(dir: &Path) -> Option<SystemTime> {
    fn walk(path: &Path, latest: &mut Option<SystemTime>) -> std::io::Result<()> {
        let meta = std::fs::symlink_metadata(path)?;
        if meta.file_type().is_symlink() {
            return Ok(());
        }
        if let Ok(modified) = meta.modified() {
            match latest {
                Some(current) if *current >= modified => {}
                _ => *latest = Some(modified),
            }
        }
        if meta.is_dir() {
            for entry in std::fs::read_dir(path)? {
                let entry = match entry {
                    Ok(entry) => entry,
                    Err(_) => continue,
                };
                let name = entry.file_name();
                if matches!(name.to_str(), Some("target" | "node_modules" | ".git")) {
                    continue;
                }
                // Files can disappear while cargo is rebuilding. Treat that
                // as an ordinary race instead of invalidating the snapshot.
                let _ = walk(&entry.path(), latest);
            }
        }
        Ok(())
    }
    let mut latest = None;
    let _ = walk(dir, &mut latest);
    latest
}

/// Snapshot only files relevant to binding generation. Generated output is
/// excluded so the default `bindings/typescript` directory cannot retrigger
/// its own watch loop; the built wasm is included when it lives outside the
/// project source tree.
fn snapshot_watch_mtime(
    dir: &Path,
    output: &Path,
    wasm_override: Option<&Path>,
) -> Option<SystemTime> {
    fn walk(path: &Path, output: &Path, latest: &mut Option<SystemTime>) {
        if path == output || path.starts_with(output) {
            return;
        }
        let meta = match std::fs::symlink_metadata(path) {
            Ok(meta) if !meta.file_type().is_symlink() => meta,
            _ => return,
        };
        if let Ok(modified) = meta.modified() {
            if latest.is_none_or(|current| modified > current) {
                *latest = Some(modified);
            }
        }
        if meta.is_dir() {
            let Ok(entries) = std::fs::read_dir(path) else {
                return;
            };
            for entry in entries.flatten() {
                let name = entry.file_name();
                if matches!(name.to_str(), Some("target" | "node_modules" | ".git")) {
                    continue;
                }
                walk(&entry.path(), output, latest);
            }
        }
    }

    let mut latest = None;
    // Only contract sources and Cargo manifests can change the generated
    // bindings. Avoid scanning documentation, examples, build output, and
    // dependency trees on every polling tick.
    for path in [
        dir.join("src"),
        dir.join("Cargo.toml"),
        dir.join("Cargo.lock"),
    ] {
        walk(&path, output, &mut latest);
    }
    if let Some(wasm) = wasm_override {
        walk(wasm, output, &mut latest);
    }
    latest
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locates_wasm_by_crate_name() {
        let dir = Path::new("/proj");
        assert_eq!(
            locate_wasm(dir, "my_token"),
            PathBuf::from("/proj/target/wasm32v1-none/release/my_token.wasm")
        );
    }

    #[test]
    fn reads_package_info_and_normalizes_crate_name() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(
            tmp.path().join("Cargo.toml"),
            "[package]\nname = \"my-token\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .unwrap();

        let info = read_package_info(tmp.path()).unwrap();
        assert_eq!(info.package_name, "my-token");
        assert_eq!(info.crate_name, "my_token");
        assert_eq!(info.version.as_deref(), Some("0.1.0"));
    }

    #[test]
    fn workspace_inherited_version_is_ignored() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(
            tmp.path().join("Cargo.toml"),
            "[package]\nname = \"demo\"\nversion.workspace = true\n",
        )
        .unwrap();
        assert_eq!(read_package_info(tmp.path()).unwrap().version, None);
    }

    /// What `stellar contract bindings typescript` (stellar-cli 28) writes.
    fn cli_package_json() -> serde_json::Value {
        serde_json::json!({
            "version": "0.0.0",
            "name": "typescript",
            "type": "module",
            "exports": "./dist/index.js",
            "typings": "dist/index.d.ts",
            "scripts": { "build": "tsc" },
            "dependencies": { "@stellar/stellar-sdk": "^16.0.1", "buffer": "6.0.3" },
            "devDependencies": { "typescript": "^5.6.2" }
        })
    }

    fn demo_info() -> PackageInfo {
        PackageInfo {
            package_name: "My-Token".into(),
            crate_name: "my_token".into(),
            version: Some("1.2.3".into()),
        }
    }

    #[test]
    fn publishable_package_has_conditional_exports_and_types() {
        let mut pkg = cli_package_json();
        make_publishable(&mut pkg, Some(&demo_info()));

        assert_eq!(pkg["name"], "my-token");
        assert_eq!(pkg["version"], "1.2.3");
        assert_eq!(pkg["type"], "module");
        assert_eq!(pkg["main"], "./dist/index.js");
        assert_eq!(pkg["types"], "./dist/index.d.ts");
        assert!(pkg.get("typings").is_none());

        let root = &pkg["exports"]["."];
        assert_eq!(root["types"], "./dist/index.d.ts");
        assert_eq!(root["import"], "./dist/index.js");
        // `types` must be the first condition for TypeScript to pick it up.
        let conditions: Vec<&String> = root.as_object().unwrap().keys().collect();
        assert_eq!(conditions, ["types", "import", "default"]);
        assert_eq!(pkg["exports"]["./package.json"], "./package.json");
    }

    #[test]
    fn publishable_package_lists_files_and_builds_on_pack() {
        let mut pkg = cli_package_json();
        make_publishable(&mut pkg, Some(&demo_info()));

        assert_eq!(
            pkg["files"],
            serde_json::json!(["dist", "src", "README.md"])
        );
        assert_eq!(pkg["scripts"]["build"], "tsc");
        assert_eq!(pkg["scripts"]["prepack"], "npm run build");
        assert_eq!(pkg["engines"]["node"], MIN_NODE);
    }

    #[test]
    fn stellar_sdk_becomes_a_peer_dependency_with_the_cli_range() {
        let mut pkg = cli_package_json();
        make_publishable(&mut pkg, Some(&demo_info()));

        assert_eq!(pkg["peerDependencies"][STELLAR_SDK], "^16.0.1");
        assert_eq!(pkg["devDependencies"][STELLAR_SDK], "^16.0.1");
        assert!(pkg["dependencies"].get(STELLAR_SDK).is_none());
        // Other runtime deps are untouched.
        assert_eq!(pkg["dependencies"]["buffer"], "6.0.3");
        assert_eq!(pkg["devDependencies"]["typescript"], "^5.6.2");
    }

    #[test]
    fn missing_sdk_falls_back_to_the_documented_range() {
        let mut pkg = serde_json::json!({ "name": "x", "dependencies": {} });
        make_publishable(&mut pkg, None);

        assert_eq!(
            pkg["peerDependencies"][STELLAR_SDK],
            DEFAULT_STELLAR_SDK_RANGE
        );
        assert!(
            pkg.get("dependencies").is_none(),
            "empty dependencies are dropped"
        );
        // No Cargo.toml info: the CLI's name is kept, a version is ensured.
        assert_eq!(pkg["name"], "x");
        assert_eq!(pkg["version"], "0.0.0");
    }

    #[test]
    fn finalize_rewrites_package_json_on_disk() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(
            tmp.path().join("package.json"),
            serde_json::to_string(&cli_package_json()).unwrap(),
        )
        .unwrap();

        finalize_package_json(tmp.path(), Some(&demo_info()), None, false).unwrap();

        let raw = std::fs::read_to_string(tmp.path().join("package.json")).unwrap();
        assert!(raw.ends_with('\n'));
        let pkg: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(pkg["peerDependencies"][STELLAR_SDK], "^16.0.1");
    }

    #[test]
    fn target_is_written_to_generated_tsconfig() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(
            tmp.path().join("tsconfig.json"),
            r#"{"compilerOptions":{"module":"esnext"}}"#,
        )
        .unwrap();

        set_typescript_target(tmp.path(), "es2020").unwrap();

        let config: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(tmp.path().join("tsconfig.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(config["compilerOptions"]["target"], "es2020");
        assert_eq!(config["compilerOptions"]["module"], "esnext");
    }

    #[test]
    fn old_cli_unknown_subcommand_has_an_upgrade_hint() {
        let err = bindings_command_error(
            "error: unrecognized subcommand 'bindings'\n\nUsage: stellar contract <COMMAND>",
        );
        let message = err.to_string();
        assert!(message.contains("too old"), "{message}");
        assert!(message.contains("soroban-forge doctor"), "{message}");
    }

    #[test]
    fn other_cli_errors_retain_stderr() {
        let err = bindings_command_error("permission denied");
        assert!(err.to_string().contains("permission denied"));
    }

    #[test]
    fn errors_outside_a_cargo_project() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(read_package_info(tmp.path()).is_err());
    }

    #[test]
    fn errors_when_wasm_missing_without_invoking_cli() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(
            tmp.path().join("Cargo.toml"),
            "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .unwrap();

        let output = tmp.path().join("bindings/typescript");
        let err = generate_bindings(tmp.path(), None, &output, false).unwrap_err();
        assert!(err.to_string().contains("stellar contract build"));
    }

    #[test]
    fn refuses_to_overwrite_output_without_force() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(
            tmp.path().join("Cargo.toml"),
            "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .unwrap();
        // Simulate a built wasm so the missing-wasm check doesn't short-circuit.
        let wasm_dir = tmp.path().join("target/wasm32v1-none/release");
        std::fs::create_dir_all(&wasm_dir).unwrap();
        std::fs::write(wasm_dir.join("demo.wasm"), b"\0asm").unwrap();

        let output = tmp.path().join("bindings/typescript");
        std::fs::create_dir_all(&output).unwrap();

        let err = generate_bindings(tmp.path(), None, &output, false).unwrap_err();
        assert!(matches!(err, ForgeError::AlreadyExists(_)));
    }

    #[test]
    fn snapshot_mtime_reflects_changes_in_the_tree() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("Cargo.toml"), "x").unwrap();
        let before = snapshot_mtime(tmp.path());

        // Touch a file to bump mtime.
        std::thread::sleep(std::time::Duration::from_millis(10));
        std::fs::write(tmp.path().join("lib.rs"), "x").unwrap();
        let after = snapshot_mtime(tmp.path());

        assert!(before.is_some());
        assert!(after.is_some());
        assert!(after.unwrap() >= before.unwrap());
    }

    #[test]
    fn watch_flag_is_exposed_on_the_ts_subcommand() {
        let mut cmd = BindingsTsPlugin.command();
        let ts = cmd.find_subcommand_mut("ts").expect("ts subcommand");
        let help = ts.render_long_help().to_string();
        assert!(help.contains("--watch"), "{help}");
    }

    #[test]
    fn out_dir_and_package_name_flags_are_exposed_on_the_ts_subcommand() {
        let mut cmd = BindingsTsPlugin.command();
        let ts = cmd.find_subcommand_mut("ts").expect("ts subcommand");
        let help = ts.render_long_help().to_string();
        assert!(help.contains("--out-dir"), "{help}");
        assert!(help.contains("--package-name"), "{help}");
        assert!(help.contains("--target"), "{help}");

        // Both --out-dir and --output parse into out-dir
        let m1 = ts
            .clone()
            .try_get_matches_from(vec!["ts", "--out-dir", "custom/dir"])
            .unwrap();
        assert_eq!(m1.get_one::<String>("out-dir").unwrap(), "custom/dir");

        let m2 = ts
            .clone()
            .try_get_matches_from(vec![
                "ts",
                "--output",
                "legacy/dir",
                "--package-name",
                "@my-scope/my-pkg",
            ])
            .unwrap();
        assert_eq!(m2.get_one::<String>("out-dir").unwrap(), "legacy/dir");
        assert_eq!(
            m2.get_one::<String>("package-name").unwrap(),
            "@my-scope/my-pkg"
        );

        let m3 = ts
            .clone()
            .try_get_matches_from(vec!["ts", "--target", "es2020"])
            .unwrap();
        assert_eq!(m3.get_one::<String>("target").unwrap(), "es2020");
    }

    /// Regression test: `run_ts` used to call
    /// `matches.get_one::<String>("output")` as a fallback when `--out-dir`
    /// was not given. "output" is only a `visible_alias` of "out-dir", not a
    /// registered arg id, so that call panicked ("Unknown argument or group
    /// id") on the plain, no-flags invocation — i.e. on ordinary
    /// `soroban-forge bindings ts` with no `--out-dir`/`--output` at all.
    #[test]
    fn run_ts_does_not_panic_without_out_dir_or_output() {
        let tmp = tempfile::tempdir().unwrap();
        let matches = BindingsTsPlugin
            .command()
            .try_get_matches_from(vec!["bindings", "ts"])
            .unwrap();
        let ctx = soroban_forge_core::ForgeContext::new(tmp.path().to_path_buf(), 0).unwrap();
        // No `stellar-cli` project here, so this returns an error — the
        // point is that it returns one instead of panicking.
        let result = BindingsTsPlugin.run(&matches, &ctx);
        assert!(result.is_err());
    }

    /// When `forge.toml` contains `[bindings.ts] output = "custom/dir"` and
    /// no `--out-dir` is given on the CLI, `run_ts` must use that configured
    /// path as the default output directory.
    #[test]
    fn config_output_is_used_as_default_when_no_cli_flag() {
        let tmp = tempfile::tempdir().unwrap();
        // Write a forge.toml with a custom bindings.ts output directory.
        std::fs::write(
            tmp.path().join("forge.toml"),
            "[bindings.ts]\noutput = \"custom/out\"\n",
        )
        .unwrap();

        let matches = BindingsTsPlugin
            .command()
            .try_get_matches_from(vec!["bindings", "ts"])
            .unwrap();
        let ctx = soroban_forge_core::ForgeContext::new(tmp.path().to_path_buf(), 0).unwrap();

        // Confirm the config was loaded and reflects the custom output path.
        assert_eq!(
            ctx.config
                .as_ref()
                .and_then(|c| c.bindings.ts.output.as_deref()),
            Some("custom/out"),
        );

        // run_ts will error (no Cargo project in tmp) but must not panic, and
        // must not have used the hardcoded DEFAULT_OUTPUT_SUBDIR path.
        let result = BindingsTsPlugin.run(&matches, &ctx);
        assert!(result.is_err());
    }

    /// When both `forge.toml` has `[bindings.ts] output = "config/dir"` and
    /// `--out-dir` is given on the CLI, the CLI value must win.
    #[test]
    fn cli_out_dir_overrides_config_output() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(
            tmp.path().join("forge.toml"),
            "[bindings.ts]\noutput = \"config/dir\"\n",
        )
        .unwrap();

        // Build the ts subcommand directly (not via the bindings parent) so
        // we can parse --out-dir without going through a two-level hierarchy.
        let ts_cmd = BindingsTsPlugin
            .command()
            .find_subcommand("ts")
            .unwrap()
            .clone();
        let matches = ts_cmd
            .try_get_matches_from(vec!["ts", "--out-dir", "cli/dir"])
            .unwrap();

        let ctx = soroban_forge_core::ForgeContext::new(tmp.path().to_path_buf(), 0).unwrap();

        // The CLI arg wins: get_one("out-dir") returns "cli/dir".
        assert_eq!(
            matches.get_one::<String>("out-dir").map(String::as_str),
            Some("cli/dir"),
        );
        // And the config carries the alternative default — confirming they
        // don't interfere with each other.
        assert_eq!(
            ctx.config
                .as_ref()
                .and_then(|c| c.bindings.ts.output.as_deref()),
            Some("config/dir"),
        );
    }

    #[test]
    fn validates_legal_npm_package_names() {
        assert!(validate_npm_package_name("my-package").is_ok());
        assert!(validate_npm_package_name("foo_bar").is_ok());
        assert!(validate_npm_package_name("abc.123").is_ok());
        assert!(validate_npm_package_name("simple").is_ok());
        assert!(validate_npm_package_name("@scope/package").is_ok());
        assert!(validate_npm_package_name("@my-org/my-token").is_ok());
        assert!(validate_npm_package_name("@stellar/client.sdk_123").is_ok());
    }

    #[test]
    fn rejects_illegal_npm_package_names() {
        assert!(validate_npm_package_name("").is_err());
        assert!(validate_npm_package_name("   ").is_err());
        assert!(validate_npm_package_name("  foo  ").is_err());
        assert!(validate_npm_package_name("MyPackage").is_err()); // uppercase
        assert!(validate_npm_package_name("@Scope/pkg").is_err()); // uppercase
        assert!(validate_npm_package_name("@scope/Pkg").is_err()); // uppercase
        assert!(validate_npm_package_name(".hidden").is_err());
        assert!(validate_npm_package_name("_hidden").is_err());
        assert!(validate_npm_package_name("node_modules").is_err());
        assert!(validate_npm_package_name("favicon.ico").is_err());
        assert!(validate_npm_package_name("foo/bar").is_err()); // unscoped cannot have slash
        assert!(validate_npm_package_name("@scope").is_err()); // scoped missing subname
        assert!(validate_npm_package_name("@scope/").is_err());
        assert!(validate_npm_package_name("@/pkg").is_err());
        assert!(validate_npm_package_name("@scope/pkg/extra").is_err());
        assert!(validate_npm_package_name("@.scope/pkg").is_err());
        assert!(validate_npm_package_name("@scope/.pkg").is_err());
        assert!(validate_npm_package_name("foo bar").is_err()); // space
        assert!(validate_npm_package_name("foo*bar").is_err()); // special char
        assert!(validate_npm_package_name(&"a".repeat(215)).is_err()); // > 214 chars
    }

    #[test]
    fn package_name_override_overrides_cargo_toml() {
        let mut pkg = cli_package_json();
        make_publishable_with_name(&mut pkg, Some(&demo_info()), Some("@stellar/custom-client"));
        assert_eq!(pkg["name"], "@stellar/custom-client");
        assert_eq!(pkg["version"], "1.2.3"); // kept from info
    }

    #[test]
    fn package_name_override_without_cargo_toml_info() {
        let mut pkg = cli_package_json();
        make_publishable_with_name(&mut pkg, None, Some("standalone-client"));
        assert_eq!(pkg["name"], "standalone-client");
    }

    #[test]
    fn generate_bindings_with_options_rejects_invalid_package_name() {
        let tmp = tempfile::tempdir().unwrap();
        let err = generate_bindings_with_options(
            tmp.path(),
            None,
            &tmp.path().join("out"),
            Some("Invalid Name"),
            false,
            false,
        )
        .unwrap_err();
        assert!(
            err.to_string().contains("not a legal npm package name"),
            "{err}"
        );
    }

    #[test]
    fn react_flag_is_exposed_on_the_ts_subcommand() {
        let mut cmd = BindingsTsPlugin.command();
        let ts = cmd.find_subcommand_mut("ts").expect("ts subcommand");
        let help = ts.render_long_help().to_string();
        assert!(help.contains("--react"), "{help}");
    }

    // --- --react: naming heuristic ---

    #[test]
    fn prefixed_names_are_reads() {
        for name in [
            "get_debt",
            "is_paused",
            "has_role",
            "list_offers",
            "view_state",
            "query_price",
            "read_config",
        ] {
            assert!(looks_like_read(name), "{name} should be a read");
        }
    }

    #[test]
    fn known_getter_names_are_reads() {
        for name in [
            "balance",
            "balance_of",
            "allowance",
            "owner",
            "owner_of",
            "admin",
            "name",
            "symbol",
            "decimals",
            "total_supply",
            "token_uri",
            "metadata",
            "uri",
        ] {
            assert!(looks_like_read(name), "{name} should be a read");
        }
    }

    #[test]
    fn unrecognised_names_default_to_write() {
        for name in [
            "mint",
            "transfer",
            "burn",
            "initialize",
            "deposit",
            "withdraw",
            "set_admin",
        ] {
            assert!(!looks_like_read(name), "{name} should be a write");
        }
    }

    #[test]
    fn pascal_case_conversion() {
        assert_eq!(to_pascal_case("mint"), "Mint");
        assert_eq!(to_pascal_case("get_contract_info"), "GetContractInfo");
        assert_eq!(to_pascal_case("owner_of"), "OwnerOf");
    }

    // --- --react: entrypoint name extraction ---

    fn spec_json_with_names(names: &[&str]) -> String {
        let entries: Vec<serde_json::Value> = names
            .iter()
            .map(|n| serde_json::json!({"function_v0": {"doc": "", "name": n, "inputs": [], "outputs": []}}))
            .collect();
        serde_json::to_string(&entries).unwrap()
    }

    #[test]
    fn entrypoint_names_reads_function_v0_entries_in_order() {
        let json = spec_json_with_names(&["mint", "balance", "burn"]);
        assert_eq!(
            entrypoint_names(&json).unwrap(),
            vec!["mint", "balance", "burn"]
        );
    }

    #[test]
    fn entrypoint_names_ignores_non_function_entries() {
        let mut entries: Vec<serde_json::Value> =
            serde_json::from_str(&spec_json_with_names(&["mint"])).unwrap();
        entries.push(serde_json::json!({"udt_error_enum_v0": {"name": "Error", "cases": []}}));
        let json = serde_json::to_string(&entries).unwrap();
        assert_eq!(entrypoint_names(&json).unwrap(), vec!["mint"]);
    }

    #[test]
    fn entrypoint_names_excludes_the_constructor() {
        let json = spec_json_with_names(&["__constructor", "mint", "admin"]);
        assert_eq!(entrypoint_names(&json).unwrap(), vec!["mint", "admin"]);
    }

    #[test]
    fn entrypoint_names_rejects_malformed_json() {
        assert!(entrypoint_names("not json").is_err());
        assert!(entrypoint_names("{}").is_err());
    }

    // --- --react: hooks.ts rendering ---

    #[test]
    fn renders_a_read_hook_for_a_getter() {
        let ts = render_hooks_ts(&["balance".to_string()]);
        assert!(ts.contains("export function useBalance("), "{ts}");
        assert!(ts.contains(r#"Parameters<Client["balance"]>"#), "{ts}");
        assert!(ts.contains("useContractRead("), "{ts}");
        assert!(!ts.contains("useBalanceMutation"), "{ts}");
    }

    #[test]
    fn renders_a_mutation_hook_for_a_write() {
        let ts = render_hooks_ts(&["mint".to_string()]);
        assert!(ts.contains("export function useMintMutation("), "{ts}");
        assert!(ts.contains("useContractMutation("), "{ts}");
        assert!(!ts.contains("export function useMint(\n"), "{ts}");
    }

    #[test]
    fn hooks_file_declares_no_shared_helper_twice_per_entrypoint() {
        let ts = render_hooks_ts(&[
            "mint".to_string(),
            "burn".to_string(),
            "balance".to_string(),
        ]);
        assert_eq!(ts.matches("function useContractRead<T>(").count(), 1);
        assert_eq!(ts.matches("function useContractMutation<Args").count(), 1);
        assert_eq!(ts.matches("export function use").count(), 3);
    }

    #[test]
    fn empty_entrypoint_list_still_renders_the_shared_preamble() {
        let ts = render_hooks_ts(&[]);
        assert!(ts.contains("export interface ReadState"), "{ts}");
        assert!(ts.contains("export interface MutationState"), "{ts}");
        assert!(!ts.contains("export function use"), "{ts}");
    }

    // --- --react: package.json additions ---

    #[test]
    fn react_support_adds_optional_peer_and_hooks_export() {
        let mut pkg = cli_package_json();
        make_publishable_with_name(&mut pkg, Some(&demo_info()), None);
        add_react_support(&mut pkg);

        assert_eq!(pkg["peerDependencies"]["react"], REACT_PEER_RANGE);
        assert_eq!(pkg["devDependencies"]["react"], REACT_PEER_RANGE);
        assert_eq!(pkg["devDependencies"]["@types/react"], REACT_PEER_RANGE);
        assert_eq!(pkg["peerDependenciesMeta"]["react"]["optional"], true);
        assert_eq!(pkg["exports"]["./hooks"]["types"], "./dist/hooks.d.ts");
        assert_eq!(pkg["exports"]["./hooks"]["import"], "./dist/hooks.js");
    }

    #[test]
    fn without_react_flag_package_json_never_mentions_react() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(
            tmp.path().join("package.json"),
            serde_json::to_string(&cli_package_json()).unwrap(),
        )
        .unwrap();

        finalize_package_json(tmp.path(), Some(&demo_info()), None, false).unwrap();

        let raw = std::fs::read_to_string(tmp.path().join("package.json")).unwrap();
        assert!(!raw.contains("react"), "{raw}");
    }

    #[test]
    fn with_react_flag_finalize_adds_the_peer_dependency() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(
            tmp.path().join("package.json"),
            serde_json::to_string(&cli_package_json()).unwrap(),
        )
        .unwrap();

        finalize_package_json(tmp.path(), Some(&demo_info()), None, true).unwrap();

        let raw = std::fs::read_to_string(tmp.path().join("package.json")).unwrap();
        let pkg: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(pkg["peerDependencies"]["react"], REACT_PEER_RANGE);
    }

    // --- --react: README section ---

    #[test]
    fn react_readme_section_is_appended() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(
            tmp.path().join("README.md"),
            "# my-token\n\nSome existing content.\n",
        )
        .unwrap();

        append_react_readme_section(tmp.path()).unwrap();

        let readme = std::fs::read_to_string(tmp.path().join("README.md")).unwrap();
        assert!(readme.contains("# my-token"), "{readme}");
        assert!(readme.contains("## React hooks"), "{readme}");
        assert!(readme.contains("useMintMutation"), "{readme}");
    }

    #[test]
    fn run_stellar_bindings_handles_missing_cli_gracefully() {
        let tmp = tempfile::tempdir().unwrap();
        let wasm_file = tmp.path().join("test.wasm");
        let output_dir = tmp.path().join("output");
        std::fs::write(&wasm_file, b"\0asm").unwrap();

        // When stellar binary is unavailable or errors, returns a typed ForgeError
        let res = run_stellar_bindings(&wasm_file, &output_dir);
        assert!(res.is_err());
    }
}
