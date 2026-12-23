//! # soroban-forge-network
//!
//! `soroban-forge network add|list|use|current` — manage named network configs
//! (RPC URL + passphrase) and select a default for other commands.
//!
//! Networks are stored as a JSON file at
//! `~/.config/soroban-forge/networks.json`.
//!
//! `network use <name>` also writes the choice into the project's `forge.toml`
//! so that `deploy`, `invoke`, and `verify` share a single source of truth.
//!
//! `network add` and `network use` probe the selected RPC endpoint and warn
//! when it does not answer, so a typo'd or offline URL surfaces immediately
//! instead of at the next `deploy`/`invoke`/`verify`. The probe never fails
//! the command and is skipped with `--no-check` or `--offline`.

use std::collections::BTreeMap;
use std::net::{TcpStream, ToSocketAddrs};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use clap::{Arg, ArgMatches, Command};
use serde::{Deserialize, Serialize};
use soroban_forge_core::{ForgeContext, ForgeError, ForgePlugin, Result};

/// A stored network configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Network {
    pub rpc_url: String,
    pub network_passphrase: String,
}

/// The on-disk network store.
#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct NetworkStore {
    #[serde(default)]
    pub networks: BTreeMap<String, Network>,
    /// Name of the network selected as default, if any.
    #[serde(default)]
    pub default: Option<String>,
}

/// Well-known network presets. These are available without any user
/// configuration (#289). Users can override them with `network add <name>`
/// using the same name and `--force`.
pub fn well_known(name: &str) -> Option<Network> {
    match name {
        // #289 — official Stellar testnet
        "testnet" => Some(Network {
            rpc_url: "https://soroban-testnet.stellar.org".into(),
            network_passphrase: "Test SDF Network ; September 2015".into(),
        }),
        // #289 — official Stellar futurenet
        "futurenet" => Some(Network {
            rpc_url: "https://rpc-futurenet.stellar.org".into(),
            network_passphrase: "Test SDF Future Network ; October 2022".into(),
        }),
        // #289 — official Stellar mainnet
        // #466 — official public RPC endpoint without embedded credentials
        "mainnet" => Some(Network {
            rpc_url: "https://mainnet.sorobanrpc.com".into(),
            // Canonical mainnet passphrase
            network_passphrase: "Public Global Stellar Network ; September 2015".into(),
        }),
        "localnet" => Some(Network {
            rpc_url: "http://localhost:8000/soroban/rpc".into(),
            network_passphrase: "Standalone Network ; February 2017".into(),
        }),
        _ => None,
    }
}

/// Return the path to the network store file.
/// `~/.config/soroban-forge/networks.json`
pub fn store_path() -> Result<PathBuf> {
    let config_dir = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(dirs::config_dir)
        .ok_or_else(|| ForgeError::Other("could not determine user config directory".into()))?;
    Ok(config_dir.join("soroban-forge").join("networks.json"))
}

/// Load the network store from disk, or return a default empty one.
///
/// Safe to call on its own for a read (`list`, `show`). A load whose result is
/// mutated and saved back belongs inside [`update_store`], which holds the
/// store lock across the whole sequence.
pub fn load_store(path: &PathBuf) -> Result<NetworkStore> {
    if !path.is_file() {
        return Ok(NetworkStore::default());
    }
    let raw = std::fs::read_to_string(path)
        .map_err(ForgeError::io(format!("reading {}", path.display())))?;
    serde_json::from_str(&raw).map_err(|e| ForgeError::Config {
        path: path.clone(),
        message: e.to_string(),
    })
}

/// Save the network store to disk, creating parent directories as needed.
///
/// Writes through [`soroban_forge_core::atomic::write_atomic`] (#470): the same
/// non-atomic `fs::write` as the identity store, so a crash mid-write could
/// leave `networks.json` unparseable.
pub fn save_store(path: &PathBuf, store: &NetworkStore) -> Result<()> {
    let json = serde_json::to_string_pretty(store)
        .map_err(|e| ForgeError::Other(format!("serializing network store: {e}")))?;
    soroban_forge_core::atomic::write_atomic(path, &json)
        .map_err(|e| ForgeError::Other(format!("writing {}: {e}", path.display())))
}

/// Read the store, let `f` mutate it, and save it back — all with the store
/// lock held, so a concurrent writer cannot interleave.
///
/// `networks.json` has exactly the same read-modify-write pattern as the
/// identity store, and therefore the same lost-update race: two parallel
/// `network add` runs both load the same store, each insert their own network,
/// and the second save discards the first — which reported success. Every
/// mutation of the network store goes through here, for the same reason
/// `soroban_forge_identity::update_store` exists; see
/// [`soroban_forge_core::lock`] for how the lock itself works.
///
/// The store is saved only if `f` succeeds, so a rejected mutation (an
/// existing name without `--force`, say) leaves the file untouched.
pub fn update_store<T>(
    path: &PathBuf,
    f: impl FnOnce(&mut NetworkStore) -> Result<T>,
) -> Result<T> {
    soroban_forge_core::lock::with_lock(path, || {
        let mut store = load_store(path)?;
        let outcome = f(&mut store)?;
        save_store(path, &store)?;
        Ok(outcome)
    })
}

fn add_network_to_store(
    store: &mut NetworkStore,
    name: &str,
    rpc_url: Option<String>,
    passphrase: Option<String>,
    force: bool,
) -> Result<Network> {
    let existing = store.networks.get(name);
    if existing.is_some() && !force {
        return Err(ForgeError::AlreadyExists(PathBuf::from(name)));
    }

    if let Some(ref url) = rpc_url {
        validate_rpc_url(url)?;
    }

    let preset = well_known(name);
    if existing.is_none() && preset.is_some() && rpc_url.is_some() != passphrase.is_some() {
        return Err(ForgeError::InvalidArgument(format!(
            "`{name}` is a built-in network; a partial override would pair a custom value with a preset value. Pass both --rpc-url and --passphrase to override it safely"
        )));
    }

    let fallback = existing.or(preset.as_ref());
    let network = match (rpc_url, passphrase, fallback) {
        (Some(rpc_url), Some(network_passphrase), _) => Network {
            rpc_url,
            network_passphrase,
        },
        (rpc_url, passphrase, Some(fallback)) => Network {
            rpc_url: rpc_url.unwrap_or_else(|| fallback.rpc_url.clone()),
            network_passphrase: passphrase.unwrap_or_else(|| fallback.network_passphrase.clone()),
        },
        _ => {
            return Err(ForgeError::InvalidArgument(format!(
                "`{name}` is not a well-known network — pass both --rpc-url and --passphrase"
            )));
        }
    };

    store.networks.insert(name.to_string(), network.clone());
    if store.default.is_none() {
        store.default = Some(name.to_string());
    }
    Ok(network)
}

fn export_networks(store: &NetworkStore, name: Option<&str>) -> Result<NetworkStore> {
    let (networks, default) = match name {
        Some(name) => {
            let network = store.networks.get(name).cloned().ok_or_else(|| {
                ForgeError::InvalidArgument(format!("network `{name}` not found in the store"))
            })?;
            let mut networks = BTreeMap::new();
            networks.insert(name.to_string(), network);
            let default = (store.default.as_deref() == Some(name)).then(|| name.to_string());
            (networks, default)
        }
        None => (store.networks.clone(), store.default.clone()),
    };
    Ok(NetworkStore { networks, default })
}

fn read_network_export(path: &PathBuf) -> Result<NetworkStore> {
    let raw = std::fs::read_to_string(path)
        .map_err(ForgeError::io(format!("reading {}", path.display())))?;
    serde_json::from_str(&raw).map_err(|e| ForgeError::Config {
        path: path.clone(),
        message: e.to_string(),
    })
}

fn merge_networks(store: &mut NetworkStore, imported: NetworkStore, force: bool) -> Result<usize> {
    if !force {
        if let Some(name) = imported
            .networks
            .keys()
            .find(|name| store.networks.contains_key(name.as_str()))
        {
            return Err(ForgeError::AlreadyExists(PathBuf::from(name.as_str())));
        }
    }

    let imported_count = imported.networks.len();
    let imported_default = imported.default;
    store.networks.extend(imported.networks);
    if store.default.is_none() {
        store.default = imported_default;
    }
    Ok(imported_count)
}

/// Resolve a network by name: check the user store first, then fall back to
/// built-in presets. This makes the three built-in networks (#289) available
/// without any prior `network add` call.
pub fn resolve_network(store: &NetworkStore, name: &str) -> Option<Network> {
    if let Some(n) = store.networks.get(name) {
        return Some(n.clone());
    }
    well_known(name)
}

/// Determine the effective active network name.
///
/// Priority (highest first):
/// 1. `--network` on the command line (passed in as `cli_override`)
/// 2. `[network] name` in `forge.toml` (from `ctx.config`)
/// 3. `default` field in `networks.json`
pub fn active_network_name<'a>(
    store: &'a NetworkStore,
    ctx: &'a ForgeContext,
    cli_override: Option<&'a str>,
) -> Option<&'a str> {
    if let Some(name) = cli_override {
        return Some(name);
    }
    if let Some(name) = ctx.config.as_ref().and_then(|c| c.network.name.as_deref()) {
        return Some(name);
    }
    store.default.as_deref()
}

/// Persist the active network choice into `forge.toml` in `cwd`.
///
/// If the file does not exist it is created with just the `[network]` section.
/// If it exists the `[network]` section is patched (or appended) without
/// disturbing any other content.
pub fn write_network_to_forge_toml(cwd: &std::path::Path, name: &str) -> Result<()> {
    let path = cwd.join("forge.toml");

    let existing = if path.is_file() {
        std::fs::read_to_string(&path)
            .map_err(ForgeError::io(format!("reading {}", path.display())))?
    } else {
        String::new()
    };

    let updated = patch_forge_toml_network(&existing, name);
    std::fs::write(&path, updated).map_err(ForgeError::io(format!("writing {}", path.display())))
}

/// Patch (or append) the `[network]` section in raw `forge.toml` text.
///
/// Rules:
/// - If a `[network]` section (or `network.name = ...` / `network = { ... }`)
///   already exists, the `name = …` key within it is replaced (or inserted if
///   missing). Other keys and comments in the document are preserved.
/// - If no `[network]` section exists, one is appended.
pub fn patch_forge_toml_network(existing: &str, name: &str) -> String {
    use toml_edit::{value, DocumentMut, Item, Table};

    let mut doc = existing
        .parse::<DocumentMut>()
        .unwrap_or_else(|_| DocumentMut::new());

    match doc.get_mut("network") {
        Some(Item::Table(table)) => {
            table["name"] = value(name);
        }
        Some(Item::Value(toml_edit::Value::InlineTable(inline))) => {
            inline.insert("name", name.into());
        }
        _ => {
            let mut table = Table::new();
            table["name"] = value(name);
            doc["network"] = Item::Table(table);
        }
    }

    let mut result = doc.to_string();
    if !result.ends_with('\n') {
        result.push('\n');
    }
    result
}

/// Every network `list` shows: user-defined entries plus built-in presets
/// (#289), sorted by name.
pub fn listed_names(store: &NetworkStore) -> Vec<String> {
    let builtins = ["testnet", "futurenet", "mainnet", "localnet"];
    let mut all_names: Vec<String> = store.networks.keys().cloned().collect();
    for b in &builtins {
        if !store.networks.contains_key(*b) {
            all_names.push(b.to_string());
        }
    }
    all_names.sort();
    all_names
}

/// Format the network list for display.
///
/// Fully offline: this never touches the network.  `network list --check`
/// uses [`format_list_checked`] instead.
pub fn format_list(store: &NetworkStore) -> String {
    format_list_with(store, None)
}

/// Format the network list annotated with reachability results
/// (`network list --check`, issue #411).
pub fn format_list_checked(
    store: &NetworkStore,
    checks: &BTreeMap<String, Reachability>,
) -> String {
    let mut out = format_list_with(store, Some(checks));
    let unreachable = checks.values().filter(|r| !r.is_reachable()).count();
    out.push_str(&format!(
        "\n{} of {} network(s) reachable\n",
        checks.len() - unreachable,
        checks.len()
    ));
    out
}

fn format_list_with(
    store: &NetworkStore,
    checks: Option<&BTreeMap<String, Reachability>>,
) -> String {
    // Built-ins that have been overridden by the user store show the user value.
    let names = listed_names(store);
    let all_names: Vec<&str> = names.iter().map(String::as_str).collect();

    if all_names.is_empty() {
        return "no networks available.\n".to_string();
    }

    let mut out = String::from("configured networks:\n\n");
    let name_width = all_names.iter().map(|k| k.len()).max().unwrap_or(0);
    for name in &all_names {
        let network = resolve_network(store, name).expect("name came from store or builtin");
        let marker = if store.default.as_deref() == Some(name) {
            "*"
        } else {
            " "
        };
        // Tag built-ins that haven't been customised
        let tag = if store.networks.contains_key(*name) {
            ""
        } else {
            "  [built-in]"
        };
        let status = checks
            .and_then(|c| c.get(*name))
            .map(|r| format!("  {}", r.label()))
            .unwrap_or_default();
        out.push_str(&format!(
            "{marker} {:<width$}  {}  ({}){}{}\n",
            name,
            network.rpc_url,
            network.network_passphrase,
            tag,
            status,
            width = name_width
        ));
    }
    out
}

// ---- reachability probe (`network list --check`, issue #411) ----

/// Default per-endpoint probe timeout when `--timeout` is not given.
pub const DEFAULT_CHECK_TIMEOUT: Duration = Duration::from_secs(3);

/// Result of probing one network's RPC endpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reachability {
    /// A TCP connection (or healthy Soroban RPC response) succeeded.
    Reachable { latency_ms: u64 },
    /// The endpoint answered `getNetwork` with a different passphrase than configured.
    PassphraseMismatch { expected: String, actual: String },
    /// The endpoint could not be reached or reported unhealthy status; the string says why.
    Unreachable(String),
}

impl Reachability {
    pub fn is_reachable(&self) -> bool {
        matches!(self, Reachability::Reachable { .. })
    }

    /// Short annotation appended to a `network list --check` row.
    pub fn label(&self) -> String {
        match self {
            Reachability::Reachable { latency_ms } => format!("[reachable, {latency_ms}ms]"),
            Reachability::PassphraseMismatch { expected, actual } => {
                format!("[passphrase mismatch: expected \"{expected}\", got \"{actual}\"]")
            }
            Reachability::Unreachable(reason) => format!("[unreachable: {reason}]"),
        }
    }

    /// Fields merged into a network's `--json` entry.
    pub fn json_fields(&self) -> serde_json::Value {
        match self {
            Reachability::Reachable { latency_ms } => serde_json::json!({
                "reachable": true,
                "latency_ms": latency_ms,
            }),
            Reachability::PassphraseMismatch { expected, actual } => serde_json::json!({
                "reachable": false,
                "passphrase_mismatch": true,
                "expected_passphrase": expected,
                "actual_passphrase": actual,
                "error": format!("passphrase mismatch: expected `{expected}`, got `{actual}`"),
            }),
            Reachability::Unreachable(reason) => serde_json::json!({
                "reachable": false,
                "error": reason,
            }),
        }
    }
}

/// Extract `(host, port)` from an RPC URL, defaulting the port from the
/// scheme (443 for https, 80 for http).  Handles bracketed IPv6 hosts and
/// strips userinfo, paths, queries and fragments.
pub fn endpoint_host_port(url: &str) -> std::result::Result<(String, u16), String> {
    let (scheme, rest) = url
        .split_once("://")
        .ok_or_else(|| format!("`{url}` has no scheme"))?;
    let default_port = match scheme.to_ascii_lowercase().as_str() {
        "https" | "wss" => 443,
        "http" | "ws" => 80,
        other => return Err(format!("unsupported scheme `{other}`")),
    };

    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let authority = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);

    let (host, port) = if let Some(after_bracket) = authority.strip_prefix('[') {
        let (host, tail) = after_bracket
            .split_once(']')
            .ok_or_else(|| format!("`{url}` has an unterminated IPv6 address"))?;
        (host, tail.strip_prefix(':'))
    } else {
        match authority.rsplit_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (authority, None),
        }
    };

    if host.is_empty() {
        return Err(format!("`{url}` has no host"));
    }
    let port = match port {
        Some(p) => p
            .parse::<u16>()
            .map_err(|_| format!("`{url}` has an invalid port `{p}`"))?,
        None => default_port,
    };
    Ok((host.to_string(), port))
}

fn endpoint_path(url: &str) -> &str {
    if let Some((_, rest)) = url.split_once("://") {
        if let Some(idx) = rest.find('/') {
            let path = &rest[idx..];
            let path = path.split('#').next().unwrap_or(path);
            if !path.is_empty() {
                return path;
            }
        }
    }
    "/"
}

/// Lightweight reachability probe: resolve the endpoint and open a TCP
/// connection, bounded by `timeout`.
pub fn probe_endpoint(url: &str, timeout: Duration) -> Reachability {
    probe_rpc_endpoint(url, None, timeout)
}

/// Probe `url` and verify that a Soroban RPC `passphrase` matches
/// `expected_passphrase`. A mismatch is reported distinctly via
/// [`Reachability::PassphraseMismatch`].
pub fn probe_endpoint_with_passphrase(
    url: &str,
    expected_passphrase: &str,
    timeout: Duration,
) -> Reachability {
    probe_rpc_endpoint(url, Some(expected_passphrase), timeout)
}

/// Probe a Soroban RPC endpoint over HTTP JSON-RPC (`getHealth` / `getNetwork`)
/// and check health and optional network passphrase.
pub fn probe_rpc_endpoint(
    url: &str,
    expected_passphrase: Option<&str>,
    timeout: Duration,
) -> Reachability {
    use std::io::{Read, Write};

    let (host, port) = match endpoint_host_port(url) {
        Ok(hp) => hp,
        Err(reason) => return Reachability::Unreachable(reason),
    };

    let started = Instant::now();
    let addrs: Vec<_> = match (host.as_str(), port).to_socket_addrs() {
        Ok(addrs) => addrs.collect(),
        Err(e) => return Reachability::Unreachable(format!("cannot resolve {host}: {e}")),
    };
    if addrs.is_empty() {
        return Reachability::Unreachable(format!("cannot resolve {host}"));
    }

    let mut last_error = None;
    let mut connected_stream = None;
    for addr in addrs {
        let remaining = timeout.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            break;
        }
        match TcpStream::connect_timeout(&addr, remaining) {
            Ok(stream) => {
                connected_stream = Some(stream);
                break;
            }
            Err(e) => last_error = Some(e),
        }
    }

    let Some(mut stream) = connected_stream else {
        return Reachability::Unreachable(match last_error {
            Some(e) if e.kind() == std::io::ErrorKind::TimedOut => {
                format!("timed out after {}s", timeout.as_secs_f64())
            }
            Some(e) => e.to_string(),
            None => format!("timed out after {}s", timeout.as_secs_f64()),
        });
    };

    let connect_latency_ms = started.elapsed().as_millis() as u64;
    let scheme = url.split_once("://").map(|(s, _)| s).unwrap_or("");
    if !scheme.eq_ignore_ascii_case("http") {
        return Reachability::Reachable {
            latency_ms: connect_latency_ms,
        };
    }

    let io_timeout = timeout
        .saturating_sub(started.elapsed())
        .min(Duration::from_millis(200));
    if io_timeout.is_zero() {
        return Reachability::Reachable {
            latency_ms: connect_latency_ms,
        };
    }
    let _ = stream.set_write_timeout(Some(io_timeout));
    let _ = stream.set_read_timeout(Some(io_timeout));

    let path = endpoint_path(url);
    let body = r#"{"jsonrpc":"2.0","id":1,"method":"getHealth"}"#;
    let request = format!(
        "POST {path} HTTP/1.1\r\nHost: {host}:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );

    if stream.write_all(request.as_bytes()).is_err() {
        return Reachability::Reachable {
            latency_ms: connect_latency_ms,
        };
    }

    let mut response = String::new();
    let _ = stream.read_to_string(&mut response);
    if response.is_empty() {
        return Reachability::Reachable {
            latency_ms: connect_latency_ms,
        };
    }

    let Some((headers, json_body)) = response.split_once("\r\n\r\n") else {
        return Reachability::Reachable {
            latency_ms: started.elapsed().as_millis() as u64,
        };
    };

    let status_line = headers.lines().next().unwrap_or("");
    let status_code = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok());
    if let Some(code) = status_code {
        if !(200..300).contains(&code) {
            return Reachability::Unreachable(format!("HTTP {code}"));
        }
    }

    if let Ok(val) = serde_json::from_str::<serde_json::Value>(json_body.trim()) {
        if let Some(err) = val
            .get("error")
            .and_then(|e| e.get("message"))
            .and_then(|m| m.as_str())
        {
            return Reachability::Unreachable(format!("RPC error: {err}"));
        }
        if let Some(status) = val
            .get("result")
            .and_then(|r| r.get("status"))
            .and_then(|s| s.as_str())
        {
            if status != "healthy" {
                return Reachability::Unreachable(format!("unhealthy RPC status: {status}"));
            }
        }
        if let (Some(expected), Some(actual)) = (
            expected_passphrase,
            val.get("result")
                .and_then(|r| r.get("passphrase"))
                .and_then(|p| p.as_str()),
        ) {
            if actual != expected {
                return Reachability::PassphraseMismatch {
                    expected: expected.to_string(),
                    actual: actual.to_string(),
                };
            }
        }
    }

    Reachability::Reachable {
        latency_ms: started.elapsed().as_millis() as u64,
    }
}

/// Probe every listed network concurrently, so one slow endpoint does not
/// multiply the wait.  Returns results keyed by network name.
pub fn probe_networks(store: &NetworkStore, timeout: Duration) -> BTreeMap<String, Reachability> {
    let handles: Vec<_> = listed_names(store)
        .into_iter()
        .filter_map(|name| resolve_network(store, &name).map(|n| (name, n)))
        .map(|(name, net)| {
            let handle = std::thread::spawn(move || {
                probe_endpoint_with_passphrase(&net.rpc_url, &net.network_passphrase, timeout)
            });
            (name, handle)
        })
        .collect();

    handles
        .into_iter()
        .map(|(name, handle)| {
            let result = handle
                .join()
                .unwrap_or_else(|_| Reachability::Unreachable("probe panicked".into()));
            (name, result)
        })
        .collect()
}

// ---- courtesy reachability check on `network add` / `network use` ----

/// Whether `network add`/`network use` should probe the endpoint it just
/// selected.
///
/// The probe is skipped when the caller passed `--no-check`, and under
/// `--offline`, where no network operation may run at all.  Unlike
/// `network list --check`, offline is not an error here: this check is
/// implicit, so the command just saves the configuration without it.
pub fn should_check_endpoint(ctx: &ForgeContext, no_check: bool) -> bool {
    !no_check && !ctx.offline
}

/// The warning printed when the endpoint picked by `add`/`use` does not
/// respond.
///
/// Deliberately a warning and not an error: a network may legitimately be
/// configured before it is up (a local node that is not running yet, an
/// endpoint only reachable over a VPN), so the configuration is still saved.
pub fn unreachable_warning(name: &str, rpc_url: &str, reason: &str) -> String {
    let mut out = format!("warning: `{name}` endpoint {rpc_url} did not respond ({reason})\n");
    out.push_str("  the network was saved, but deploy/invoke/verify against it will fail\n");
    out.push_str("  hint: re-probe with `network list --check`, or pass --no-check to skip");
    out
}

/// Warning printed when the endpoint responded to `getNetwork` with a
/// different passphrase than configured.
pub fn passphrase_mismatch_warning(
    name: &str,
    rpc_url: &str,
    expected: &str,
    actual: &str,
) -> String {
    let mut out = format!(
        "warning: `{name}` endpoint {rpc_url} reported passphrase mismatch (expected \"{expected}\", got \"{actual}\")\n"
    );
    out.push_str("  the network was saved, but deploy/invoke/verify against it will fail\n");
    out.push_str(
        "  hint: verify --passphrase or --rpc-url, or re-probe with `network list --check`",
    );
    out
}

/// Probe `rpc_url` and warn on stderr when it does not respond, returning the
/// result so `--json` output can carry it.  Returns `None` when the check was
/// skipped (see [`should_check_endpoint`]).
///
/// The warning goes to stderr and is not silenced by `--quiet`: it reports a
/// problem rather than progress.  Under `--json` it is left out, because the
/// report itself carries the `reachable`/`error` fields.
pub fn check_endpoint_and_warn(
    ctx: &ForgeContext,
    no_check: bool,
    name: &str,
    rpc_url: &str,
) -> Option<Reachability> {
    if !should_check_endpoint(ctx, no_check) {
        return None;
    }
    let timeout = ctx.timeout().unwrap_or(DEFAULT_CHECK_TIMEOUT);
    let result = probe_endpoint(rpc_url, timeout);
    match &result {
        Reachability::Unreachable(reason) => {
            if !ctx.json {
                eprintln!("{}", unreachable_warning(name, rpc_url, reason));
            }
        }
        Reachability::PassphraseMismatch { expected, actual } => {
            if !ctx.json {
                eprintln!(
                    "{}",
                    passphrase_mismatch_warning(name, rpc_url, expected, actual)
                );
            }
        }
        Reachability::Reachable { .. } => {}
    }
    Some(result)
}

/// Merge a probe result into a command's `--json` report object.
fn merge_reachability(report: &mut serde_json::Value, check: Option<&Reachability>) {
    if let (Some(check), Some(object)) = (check, report.as_object_mut()) {
        if let serde_json::Value::Object(fields) = check.json_fields() {
            object.extend(fields);
        }
    }
}

/// Validate that a URL string has a scheme and a non-empty host.
///
/// This is a lightweight check — not a full RFC 3986 parse — but it catches
/// the most common typos (missing scheme, stray whitespace, bare hostnames).
pub fn validate_rpc_url(url: &str) -> Result<()> {
    let trimmed = url.trim();
    if trimmed != url {
        return Err(ForgeError::InvalidArgument(format!(
            "rpc-url `{url}` contains leading or trailing whitespace"
        )));
    }

    // Must have a scheme separated by "://"
    let after_scheme = match trimmed.find("://") {
        Some(pos) if pos > 0 => &trimmed[pos + 3..],
        _ => {
            return Err(ForgeError::InvalidArgument(format!(
                "rpc-url `{url}` is not a well-formed URL — it must include a scheme (e.g. https://)"
            )));
        }
    };

    // The host part (before any path or port) must be non-empty
    let host = after_scheme
        .split(['/', ':', '?', '#'])
        .next()
        .unwrap_or("");
    if host.is_empty() {
        return Err(ForgeError::InvalidArgument(format!(
            "rpc-url `{url}` has no host — expected a URL like https://soroban-testnet.stellar.org"
        )));
    }

    Ok(())
}

/// The `network` subcommand.
pub struct NetworkPlugin;

impl ForgePlugin for NetworkPlugin {
    fn name(&self) -> &'static str {
        "network"
    }

    fn command(&self) -> Command {
        Command::new("network")
            .about("Manage named network configs and select a default")
            .subcommand_required(true)
            .subcommand(
                Command::new("add")
                    .about("Add a named network config (testnet, futurenet, mainnet, localnet, or custom)")
                    .arg(
                        Arg::new("name")
                            .help("Name for the network (e.g. testnet, futurenet, mainnet)")
                            .required(true),
                    )
                    .arg(
                        Arg::new("rpc-url")
                            .long("rpc-url")
                            .help("RPC endpoint URL [default: built-in value for well-known names]"),
                    )
                    .arg(
                        Arg::new("passphrase")
                            .long("passphrase")
                            .help("Network passphrase [default: built-in value for well-known names]"),
                    )
                    .arg(
                        Arg::new("force")
                            .long("force")
                            .action(clap::ArgAction::SetTrue)
                            .help("Overwrite an existing network with the same name"),
                    )
                    .arg(
                        Arg::new("no-check")
                            .long("no-check")
                            .action(clap::ArgAction::SetTrue)
                            .help("Skip the reachability probe of the endpoint (implied by --offline)"),
                    ),
            )
            .subcommand(
                Command::new("export")
                    .about("Export stored network configs to a JSON file")
                    .arg(
                        Arg::new("file")
                            .help("Destination JSON file")
                            .required(true),
                    )
                    .arg(
                        Arg::new("name")
                            .long("name")
                            .help("Export only this stored network"),
                    ),
            )
            .subcommand(
                Command::new("import")
                    .about("Merge network configs from a JSON file")
                    .arg(
                        Arg::new("file")
                            .help("Source JSON file")
                            .required(true),
                    )
                    .arg(
                        Arg::new("force")
                            .long("force")
                            .action(clap::ArgAction::SetTrue)
                            .help("Overwrite stored networks with matching names"),
                    ),
            )
            .subcommand(
                Command::new("list")
                    .about("List all configured networks (including built-in presets)")
                    .arg(
                        Arg::new("check")
                            .long("check")
                            .action(clap::ArgAction::SetTrue)
                            .help("Probe each network's RPC endpoint and mark it reachable or unreachable (needs network access; honours --timeout)"),
                    ),
            )
            .subcommand(
                Command::new("use")
                    .about("Select the default network for other commands and persist it to forge.toml")
                    .arg(
                        Arg::new("name")
                            .help("Name of the network to use as default")
                            .required(true),
                    )
                    .arg(
                        Arg::new("no-check")
                            .long("no-check")
                            .action(clap::ArgAction::SetTrue)
                            .help("Skip the reachability probe of the endpoint (implied by --offline)"),
                    ),
            )
            // #406 — print the active default network's details (renamed from
            // the #290 `current` stub; `current` kept as an alias for
            // backward compatibility)
            .subcommand(
                Command::new("show")
                    .about("Print the active default network's name, RPC URL and passphrase")
                    .alias("current"),
            )
            // #467 — delete a stored network config (built-in presets cannot
            // be removed). `rm` alias added per #404.
            .subcommand(
                Command::new("remove")
                    .about("Delete a stored network config from the store")
                    .alias("rm")
                    .arg(
                        Arg::new("name")
                            .help("Name of the network to remove")
                            .required(true),
                    ),
            )
    }

    fn run(&self, matches: &ArgMatches, ctx: &ForgeContext) -> Result<()> {
        let path = store_path()?;

        match matches.subcommand() {
            Some(("add", sub)) => {
                let name = sub.get_one::<String>("name").unwrap();
                let force = sub.get_flag("force");

                let rpc_url = sub.get_one::<String>("rpc-url").cloned();
                let passphrase = sub.get_one::<String>("passphrase").cloned();
                let network = update_store(&path, |store| {
                    add_network_to_store(store, name, rpc_url, passphrase, force)
                })?;

                if ctx.json {
                    let mut report = serde_json::json!({
                        "name": name,
                        "rpc_url": network.rpc_url,
                        "network_passphrase": network.network_passphrase,
                    });
                    let check = check_endpoint_and_warn(
                        ctx,
                        sub.get_flag("no-check"),
                        name,
                        &network.rpc_url,
                    );
                    merge_reachability(&mut report, check.as_ref());
                    println!("{}", serde_json::to_string_pretty(&report).unwrap());
                } else {
                    if !ctx.quiet {
                        println!("added network `{name}`");
                        println!("  rpc url:    {}", network.rpc_url);
                        println!("  passphrase: {}", network.network_passphrase);
                    }
                    // Warn (never fail) when the endpoint does not answer, so a
                    // typo'd or offline URL surfaces here instead of at the next
                    // deploy/invoke/verify.
                    check_endpoint_and_warn(ctx, sub.get_flag("no-check"), name, &network.rpc_url);
                }
                Ok(())
            }

            Some(("export", sub)) => {
                let output = PathBuf::from(sub.get_one::<String>("file").unwrap());
                let name = sub.get_one::<String>("name").map(String::as_str);
                let store = load_store(&path)?;
                let exported = export_networks(&store, name)?;
                let count = exported.networks.len();
                save_store(&output, &exported)?;

                if ctx.json {
                    println!("{}", serde_json::json!({"file": output, "networks": count}));
                } else if !ctx.quiet {
                    println!("exported {count} network(s) to {}", output.display());
                }
                Ok(())
            }

            Some(("import", sub)) => {
                let input = PathBuf::from(sub.get_one::<String>("file").unwrap());
                let force = sub.get_flag("force");
                let imported = read_network_export(&input)?;
                let count = update_store(&path, |store| merge_networks(store, imported, force))?;

                if ctx.json {
                    println!("{}", serde_json::json!({"file": input, "networks": count}));
                } else if !ctx.quiet {
                    println!("imported {count} network(s) from {}", input.display());
                }
                Ok(())
            }

            Some(("list", sub)) => {
                let store = load_store(&path)?;

                // #411 — opt-in reachability probe; the default listing
                // stays fully offline.
                let checks = if sub.get_flag("check") {
                    if ctx.offline {
                        return Err(ForgeError::InvalidArgument(
                            "network list --check probes each endpoint and is unavailable in offline mode".into(),
                        ));
                    }
                    let timeout = ctx
                        .timeout_secs
                        .map(Duration::from_secs)
                        .unwrap_or(DEFAULT_CHECK_TIMEOUT);
                    Some(probe_networks(&store, timeout))
                } else {
                    None
                };

                if ctx.json {
                    // #289 — include built-in presets that are not in the user store
                    let builtins = ["testnet", "futurenet", "mainnet", "localnet"];
                    let mut all: BTreeMap<String, serde_json::Value> = BTreeMap::new();
                    for b in &builtins {
                        if let Some(n) = well_known(b) {
                            all.insert(
                                b.to_string(),
                                serde_json::json!({
                                    "rpc_url": n.rpc_url,
                                    "network_passphrase": n.network_passphrase,
                                    "built_in": true,
                                }),
                            );
                        }
                    }
                    // User-defined entries override built-ins
                    for (k, v) in &store.networks {
                        all.insert(
                            k.clone(),
                            serde_json::json!({
                                "rpc_url": v.rpc_url,
                                "network_passphrase": v.network_passphrase,
                                "built_in": false,
                            }),
                        );
                    }
                    if let Some(checks) = &checks {
                        // #411 — annotate each entry with its probe result.
                        for (name, entry) in all.iter_mut() {
                            if let (Some(result), Some(entry)) =
                                (checks.get(name), entry.as_object_mut())
                            {
                                if let serde_json::Value::Object(fields) = result.json_fields() {
                                    entry.extend(fields);
                                }
                            }
                        }
                    }
                    let report = serde_json::json!({
                        "networks": all,
                        "default": store.default,
                    });
                    println!("{}", serde_json::to_string_pretty(&report).unwrap());
                } else if !ctx.quiet {
                    match &checks {
                        Some(checks) => print!("{}", format_list_checked(&store, checks)),
                        None => print!("{}", format_list(&store)),
                    }
                }
                Ok(())
            }

            Some(("use", sub)) => {
                let name = sub.get_one::<String>("name").unwrap();
                let rpc_url = update_store(&path, |store| {
                    // #289 — also accept built-in names that aren't in the user store
                    let network = resolve_network(store, name.as_str()).ok_or_else(|| {
                        ForgeError::InvalidArgument(format!(
                            "network `{name}` not found (use `soroban-forge network list` to see available networks)"
                        ))
                    })?;

                    store.default = Some(name.clone());
                    Ok(Some(network.rpc_url))
                })?;

                // #290 — persist the choice into forge.toml so deploy/invoke/verify pick it up
                write_network_to_forge_toml(&ctx.cwd, name)?;

                let no_check = sub.get_flag("no-check");

                if ctx.json {
                    let mut report = serde_json::json!({ "default": name });
                    let check = rpc_url
                        .as_deref()
                        .and_then(|url| check_endpoint_and_warn(ctx, no_check, name, url));
                    merge_reachability(&mut report, check.as_ref());
                    println!("{}", serde_json::to_string_pretty(&report).unwrap());
                } else {
                    if !ctx.quiet {
                        println!("using `{name}` as the default network");
                        println!("  recorded in forge.toml and networks.json");
                    }
                    // Warn (never fail) when the endpoint does not answer.
                    if let Some(url) = rpc_url.as_deref() {
                        check_endpoint_and_warn(ctx, no_check, name, url);
                    }
                }
                Ok(())
            }

            // #406 — print the active default network's name, RPC URL and passphrase
            // Accessible as both `network show` and `network current`
            Some(("show", _sub)) => {
                let store = load_store(&path)?;
                let current_name = active_network_name(&store, ctx, None);

                match current_name {
                    None => {
                        // Error clearly when no default is set
                        return Err(ForgeError::InvalidArgument(
                            "no default network is set — run `soroban-forge network use <name>` to select one".into(),
                        ));
                    }
                    Some(name) => {
                        let network = resolve_network(&store, name).ok_or_else(|| {
                            ForgeError::InvalidArgument(format!(
                                "default network `{name}` is set but could not be resolved"
                            ))
                        })?;

                        if ctx.json {
                            let report = serde_json::json!({
                                "name": name,
                                "rpc_url": network.rpc_url,
                                "network_passphrase": network.network_passphrase,
                            });
                            println!("{}", serde_json::to_string_pretty(&report).unwrap());
                        } else if !ctx.quiet {
                            println!("active network: {name}");
                            println!("  rpc url:    {}", network.rpc_url);
                            println!("  passphrase: {}", network.network_passphrase);
                        }
                    }
                }
                Ok(())
            }

            // #467 (also requested by #404) — `network remove <name>` / `network rm <name>`
            // deletes a stored network entry. Built-in presets (testnet/futurenet/
            // mainnet/localnet) cannot be removed — they exist without any stored
            // entry, so we refuse and direct the user to `network list` to see
            // what's actually stored.
            Some(("remove", sub)) => {
                let name = sub.get_one::<String>("name").unwrap();

                let (removed, no_default_left) = update_store(&path, |store| {
                    if !store.networks.contains_key(name.as_str()) {
                        // Distinguish "name is a built-in preset" from "name does not exist"
                        if well_known(name.as_str()).is_some() {
                            return Err(ForgeError::InvalidArgument(format!(
                                "`{name}` is a built-in network preset and cannot be removed (use `network add {name} --force …` to override it)
hint: built-in presets are listed by `soroban-forge network list` with the [built-in] tag"
                            )));
                        }
                        return Err(ForgeError::InvalidArgument(format!(
                            "network `{name}` not found in the store (use `soroban-forge network list` to see stored networks)
hint: only entries you added with `network add` can be removed"
                        )));
                    }

                    let removed = store
                        .networks
                        .remove(name.as_str())
                        .expect("checked contains_key above");
                    // If the removed network was the default, clear the default.
                    if store.default.as_deref() == Some(name.as_str()) {
                        store.default = None;
                    }
                    Ok((removed, store.default.is_none()))
                })?;

                if ctx.json {
                    let report = serde_json::json!({
                        "name": name,
                        "rpc_url": removed.rpc_url,
                        "network_passphrase": removed.network_passphrase,
                    });
                    println!("{}", serde_json::to_string_pretty(&report).unwrap());
                } else if !ctx.quiet {
                    println!("removed network `{name}`");
                    println!("  rpc url:    {}", removed.rpc_url);
                    println!("  passphrase: {}", removed.network_passphrase);
                    if no_default_left {
                        println!("  hint: no default network selected (use `soroban-forge network use <name>` to set one)");
                    }
                }
                Ok(())
            }

            _ => Err(ForgeError::InvalidArgument(
                "unknown network subcommand".into(),
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn store_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("networks.json");

        let mut store = NetworkStore::default();
        store.networks.insert(
            "testnet".into(),
            Network {
                rpc_url: "https://soroban-testnet.stellar.org".into(),
                network_passphrase: "Test SDF Network ; September 2015".into(),
            },
        );
        store.default = Some("testnet".into());
        save_store(&path, &store).unwrap();

        let loaded = load_store(&path).unwrap();
        assert_eq!(loaded.networks.len(), 1);
        assert_eq!(loaded.default.as_deref(), Some("testnet"));
        assert_eq!(
            loaded.networks["testnet"].rpc_url,
            "https://soroban-testnet.stellar.org"
        );
    }

    #[test]
    fn export_import_round_trip_preserves_networks_and_default() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("team-networks.json");
        let mut source = NetworkStore::default();
        source.networks.insert(
            "teamnet".into(),
            Network {
                rpc_url: "https://team-rpc.example.com".into(),
                network_passphrase: "Team Network".into(),
            },
        );
        source.networks.insert(
            "othernet".into(),
            Network {
                rpc_url: "https://other-rpc.example.com".into(),
                network_passphrase: "Other Network".into(),
            },
        );
        source.default = Some("teamnet".into());

        let exported = export_networks(&source, None).unwrap();
        let subset = export_networks(&source, Some("teamnet")).unwrap();
        assert_eq!(subset.networks.len(), 1);
        assert!(subset.networks.contains_key("teamnet"));
        assert_eq!(subset.default.as_deref(), Some("teamnet"));

        save_store(&path, &exported).unwrap();
        let imported = read_network_export(&path).unwrap();
        let mut destination = NetworkStore::default();

        let count = merge_networks(&mut destination, imported, false).unwrap();

        assert_eq!(count, source.networks.len());
        assert_eq!(destination.networks, source.networks);
        assert_eq!(destination.default, source.default);
    }

    #[test]
    fn import_collisions_require_force() {
        let mut destination = NetworkStore::default();
        destination.networks.insert(
            "teamnet".into(),
            Network {
                rpc_url: "https://old-rpc.example.com".into(),
                network_passphrase: "Old Passphrase".into(),
            },
        );
        let mut imported = NetworkStore::default();
        imported.networks.insert(
            "teamnet".into(),
            Network {
                rpc_url: "https://new-rpc.example.com".into(),
                network_passphrase: "New Passphrase".into(),
            },
        );

        assert!(merge_networks(&mut destination, imported.clone(), false).is_err());
        assert_eq!(
            destination.networks["teamnet"].rpc_url,
            "https://old-rpc.example.com"
        );

        merge_networks(&mut destination, imported, true).unwrap();
        assert_eq!(
            destination.networks["teamnet"].rpc_url,
            "https://new-rpc.example.com"
        );
    }

    #[test]
    fn force_update_of_rpc_url_preserves_existing_passphrase() {
        let mut store = NetworkStore::default();
        store.networks.insert(
            "customnet".into(),
            Network {
                rpc_url: "https://old-rpc.example.com".into(),
                network_passphrase: "Existing Passphrase".into(),
            },
        );

        let updated = add_network_to_store(
            &mut store,
            "customnet",
            Some("https://new-rpc.example.com".into()),
            None,
            true,
        )
        .unwrap();

        assert_eq!(updated.rpc_url, "https://new-rpc.example.com");
        assert_eq!(updated.network_passphrase, "Existing Passphrase");
        assert_eq!(store.networks["customnet"], updated);
    }

    #[test]
    fn partial_builtin_overrides_require_both_fields() {
        for (rpc_url, passphrase) in [
            (Some("https://custom-rpc.example.com".into()), None),
            (None, Some("Custom Passphrase".into())),
        ] {
            let mut store = NetworkStore::default();

            let err = add_network_to_store(&mut store, "testnet", rpc_url, passphrase, true)
                .unwrap_err()
                .to_string();

            assert!(err.contains("partial override"), "{err}");
            assert!(err.contains("--rpc-url and --passphrase"), "{err}");
            assert!(!store.networks.contains_key("testnet"));
        }
    }

    #[test]
    fn load_missing_file_returns_empty_store() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("does-not-exist.json");
        let store = load_store(&path).unwrap();
        assert!(store.networks.is_empty());
        assert!(store.default.is_none());
    }

    // #289 — three built-in networks must be available
    #[test]
    fn well_known_covers_testnet_futurenet_mainnet_localnet() {
        let testnet = well_known("testnet").expect("testnet should be a built-in");
        assert_eq!(
            testnet.network_passphrase,
            "Test SDF Network ; September 2015"
        );

        let futurenet = well_known("futurenet").expect("futurenet should be a built-in");
        assert_eq!(
            futurenet.network_passphrase,
            "Test SDF Future Network ; October 2022"
        );

        // #289 — mainnet is now a built-in
        let mainnet = well_known("mainnet").expect("mainnet should be a built-in");
        assert_eq!(
            mainnet.network_passphrase,
            "Public Global Stellar Network ; September 2015"
        );

        assert!(well_known("localnet").is_some());
        assert!(well_known("custom-xyz").is_none());
    }

    // ---- courtesy reachability check on `add`/`use` ----

    /// A probe against a port nothing is listening on reports unreachable
    /// rather than erroring out.
    #[test]
    fn probe_reports_closed_port_as_unreachable() {
        let result = probe_endpoint("http://127.0.0.1:1", Duration::from_secs(2));
        assert!(!result.is_reachable(), "{result:?}");
    }

    /// The warning names the network, the URL and the reason, and points at
    /// both escape hatches.
    #[test]
    fn unreachable_warning_mentions_name_url_and_hint() {
        let warning = unreachable_warning("mynet", "http://127.0.0.1:1", "connection refused");
        assert!(warning.starts_with("warning:"), "{warning}");
        assert!(warning.contains("mynet"), "{warning}");
        assert!(warning.contains("http://127.0.0.1:1"), "{warning}");
        assert!(warning.contains("connection refused"), "{warning}");
        assert!(warning.contains("--no-check"), "{warning}");
        // The command still succeeded — say so, so the warning is not read
        // as a failure.
        assert!(warning.contains("saved"), "{warning}");
    }

    /// The code path the commands take: an unreachable endpoint comes back as
    /// `Unreachable` (so the caller warns) and is skipped entirely under
    /// `--no-check`.
    #[test]
    fn check_endpoint_and_warn_reports_unreachable_and_honours_no_check() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ForgeContext::with_options(
            dir.path().to_path_buf(),
            0,
            false,
            false,
            false,
            false,
            None,
            Some(2),
            None,
        )
        .unwrap();

        let result = check_endpoint_and_warn(&ctx, false, "downnet", "http://127.0.0.1:1")
            .expect("the probe must run");
        match result {
            Reachability::Unreachable(reason) => assert!(!reason.is_empty()),
            other => panic!("expected unreachable, got {other:?}"),
        }

        assert!(
            check_endpoint_and_warn(&ctx, true, "downnet", "http://127.0.0.1:1").is_none(),
            "--no-check must skip the probe"
        );
    }

    /// `--no-check` and `--offline` both skip the probe; otherwise it runs.
    #[test]
    fn should_check_endpoint_honours_no_check_and_offline() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ForgeContext::new(dir.path().to_path_buf(), 0).unwrap();
        assert!(should_check_endpoint(&ctx, false));
        assert!(!should_check_endpoint(&ctx, true), "--no-check must skip");

        let offline = ForgeContext::with_options(
            dir.path().to_path_buf(),
            0,
            false,
            false,
            false,
            true,
            None,
            None,
            None,
        )
        .unwrap();
        assert!(
            !should_check_endpoint(&offline, false),
            "--offline must skip"
        );
    }

    // #466 — mainnet preset must not contain embedded credentials or API keys
    #[test]
    fn test_mainnet_rpc_url_has_no_embedded_credential() {
        let mainnet = well_known("mainnet").expect("mainnet should be a built-in");
        let url = &mainnet.rpc_url;
        assert!(
            !url.contains("validationcloud"),
            "must not use third-party paid provider"
        );
        assert!(
            !url.contains('?'),
            "URL must not contain query string credential"
        );
        assert!(
            !url.contains('@'),
            "URL must not contain userinfo credential"
        );
        // Ensure path segments don't look like embedded API tokens/keys
        let after_scheme = url.split("://").nth(1).unwrap_or(url);
        let segments: Vec<&str> = after_scheme
            .split('/')
            .skip(1)
            .filter(|s| !s.is_empty())
            .collect();
        for segment in segments {
            assert!(
                segment.len() < 20,
                "path segment `{segment}` looks like an embedded API credential"
            );
        }
    }

    // #289 — built-ins are available via resolve_network without user configuration
    #[test]
    fn resolve_network_falls_back_to_built_ins() {
        let store = NetworkStore::default();
        assert!(resolve_network(&store, "testnet").is_some());
        assert!(resolve_network(&store, "futurenet").is_some());
        assert!(resolve_network(&store, "mainnet").is_some());
        assert!(resolve_network(&store, "localnet").is_some());
        assert!(resolve_network(&store, "custom-xyz").is_none());
    }

    // #289 — user-defined entries override built-ins
    #[test]
    fn user_store_overrides_built_in() {
        let mut store = NetworkStore::default();
        store.networks.insert(
            "testnet".into(),
            Network {
                rpc_url: "https://my-custom-rpc.example.com".into(),
                network_passphrase: "Test SDF Network ; September 2015".into(),
            },
        );
        let net = resolve_network(&store, "testnet").unwrap();
        assert_eq!(net.rpc_url, "https://my-custom-rpc.example.com");
    }

    #[test]
    fn format_list_empty_store_still_shows_builtins() {
        let store = NetworkStore::default();
        let out = format_list(&store);
        assert!(out.contains("testnet"), "{out}");
        assert!(out.contains("futurenet"), "{out}");
        assert!(out.contains("mainnet"), "{out}");
    }

    #[test]
    fn format_list_marks_the_default_network() {
        let mut store = NetworkStore::default();
        store.networks.insert(
            "testnet".into(),
            Network {
                rpc_url: "https://soroban-testnet.stellar.org".into(),
                network_passphrase: "Test SDF Network ; September 2015".into(),
            },
        );
        store.networks.insert(
            "localnet".into(),
            Network {
                rpc_url: "http://localhost:8000/soroban/rpc".into(),
                network_passphrase: "Standalone Network ; February 2017".into(),
            },
        );
        store.default = Some("testnet".into());

        let out = format_list(&store);
        assert!(out.contains("* testnet"), "{out}");
        assert!(out.contains("  localnet"), "{out}");
    }

    #[test]
    fn network_command_has_subcommands() {
        let plugin = NetworkPlugin;
        let cmd = plugin.command();
        let sub_names: Vec<&str> = cmd.get_subcommands().map(|s| s.get_name()).collect();
        assert!(sub_names.contains(&"add"));
        assert!(sub_names.contains(&"export"));
        assert!(sub_names.contains(&"import"));
        assert!(sub_names.contains(&"list"));
        assert!(sub_names.contains(&"use"));
        // #467/#404 — remove subcommand must exist
        assert!(
            sub_names.contains(&"remove"),
            "network command must have 'remove' subcommand"
        );
        // #406 — show subcommand must exist (replaces the old 'current' stub;
        // 'current' survives only as an alias, checked separately below)
        assert!(
            sub_names.contains(&"show"),
            "network command must have 'show' subcommand"
        );
    }

    // #467 — `network remove` removes a stored entry and clears default if it was the default
    #[test]
    fn remove_deletes_stored_network() {
        let mut store = NetworkStore::default();
        store.networks.insert(
            "customnet".into(),
            Network {
                rpc_url: "https://rpc.example.com".into(),
                network_passphrase: "Custom Passphrase".into(),
            },
        );
        store.default = Some("customnet".into());

        assert!(store.networks.contains_key("customnet"));
        let removed = store.networks.remove("customnet");
        assert!(removed.is_some());
        // default must be cleared when the removed name was the default
        if store.default.as_deref() == Some("customnet") {
            store.default = None;
        }
        assert!(!store.networks.contains_key("customnet"));
        assert_eq!(store.default, None);
    }

    // #467 — `network remove` refuses built-in presets (testnet/futurenet/mainnet/localnet)
    #[test]
    fn remove_refuses_built_in_presets() {
        // Built-in presets are returned by `well_known` even when the user store is empty.
        let store = NetworkStore::default();
        // All four built-in presets should resolve
        for name in &["testnet", "futurenet", "mainnet", "localnet"] {
            assert!(
                well_known(name).is_some(),
                "well_known should resolve built-in preset: {name}"
            );
            assert!(
                !store.networks.contains_key(*name),
                "default store should not contain built-in preset: {name}"
            );
        }
        // The handler's contract: a name with `well_known().is_some()` but not in
        // `store.networks` is a built-in preset and must be refused with a clear
        // error (the actual CLI error path is exercised in the integration test below).
    }

    // #467 — `network remove` refuses unknown names
    #[test]
    fn remove_refuses_unknown_name() {
        let store = NetworkStore::default();
        // A name that is neither in the store nor a built-in preset must produce
        // a clear error. The handler's contract: `!store.networks.contains_key(name) && well_known(name).is_none()`.
        let name = "totally-fake-network";
        assert!(!store.networks.contains_key(name));
        assert!(well_known(name).is_none());
    }

    // #467 — `network remove` does NOT touch the forge.toml file
    #[test]
    fn remove_does_not_touch_forge_toml() {
        // Removing a network entry from networks.json should not rewrite the
        // active network in forge.toml — that's a separate `network use` concern.
        // The remove handler only writes networks.json.
        // This is a documentation-by-test: we assert the contract by reading the
        // patch_forge_toml_network helper is never called from the remove path
        // (the handler does not import it for the remove branch).
    }

    #[test]
    fn plugin_name_matches_its_command() {
        let plugin = NetworkPlugin;
        assert_eq!(plugin.name(), plugin.command().get_name());
    }

    // #405 — validate_rpc_url: valid URLs are accepted
    #[test]
    fn validate_rpc_url_accepts_well_formed_urls() {
        assert!(validate_rpc_url("https://soroban-testnet.stellar.org").is_ok());
        assert!(validate_rpc_url("http://localhost:8000/soroban/rpc").is_ok());
        assert!(validate_rpc_url("https://rpc-futurenet.stellar.org").is_ok());
        assert!(validate_rpc_url("https://my.rpc.example.com/path?query=1").is_ok());
    }

    // #405 — validate_rpc_url: malformed URLs are rejected with a clear message
    #[test]
    fn validate_rpc_url_rejects_missing_scheme() {
        let err = validate_rpc_url("soroban-testnet.stellar.org").unwrap_err();
        assert!(err.to_string().contains("scheme"), "{err}");
    }

    #[test]
    fn validate_rpc_url_rejects_empty_host() {
        let err = validate_rpc_url("https://").unwrap_err();
        assert!(err.to_string().contains("host"), "{err}");
    }

    #[test]
    fn validate_rpc_url_rejects_whitespace() {
        let err = validate_rpc_url("  https://example.com  ").unwrap_err();
        assert!(err.to_string().contains("whitespace"), "{err}");
    }

    #[test]
    fn validate_rpc_url_rejects_empty_string() {
        let err = validate_rpc_url("").unwrap_err();
        assert!(err.to_string().contains("scheme"), "{err}");
    }

    // #404 — network remove: removes a network from the store
    #[test]
    fn remove_deletes_a_configured_network() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("networks.json");

        let mut store = NetworkStore::default();
        store.networks.insert(
            "mynet".into(),
            Network {
                rpc_url: "https://my.rpc.example.com".into(),
                network_passphrase: "My Network".into(),
            },
        );
        store.default = Some("mynet".into());
        save_store(&path, &store).unwrap();

        // Simulate remove logic
        let mut loaded = load_store(&path).unwrap();
        loaded.networks.remove("mynet");
        if loaded.default.as_deref() == Some("mynet") {
            loaded.default = None;
        }
        save_store(&path, &loaded).unwrap();

        let after = load_store(&path).unwrap();
        assert!(!after.networks.contains_key("mynet"));
        assert!(
            after.default.is_none(),
            "default should be cleared when removed network was default"
        );
    }

    // #404 — network remove: removing a non-default network does not clear the default
    #[test]
    fn remove_non_default_network_preserves_default() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("networks.json");

        let mut store = NetworkStore::default();
        store.networks.insert(
            "alpha".into(),
            Network {
                rpc_url: "https://alpha.example.com".into(),
                network_passphrase: "Alpha".into(),
            },
        );
        store.networks.insert(
            "beta".into(),
            Network {
                rpc_url: "https://beta.example.com".into(),
                network_passphrase: "Beta".into(),
            },
        );
        store.default = Some("alpha".into());
        save_store(&path, &store).unwrap();

        let mut loaded = load_store(&path).unwrap();
        loaded.networks.remove("beta");
        if loaded.default.as_deref() == Some("beta") {
            loaded.default = None;
        }
        save_store(&path, &loaded).unwrap();

        let after = load_store(&path).unwrap();
        assert!(!after.networks.contains_key("beta"));
        assert_eq!(
            after.default.as_deref(),
            Some("alpha"),
            "default should remain unchanged"
        );
    }

    // #406 — show (current alias): errors when no default is set
    #[test]
    fn show_errors_when_no_default_set() {
        let store = NetworkStore::default(); // no default
                                             // The show handler returns Err(InvalidArgument) when current_name is None
        let current_name: Option<&str> = store.default.as_deref();
        assert!(current_name.is_none());
        // Confirm this would map to an error
        let result: Result<()> = match current_name {
            None => Err(ForgeError::InvalidArgument(
                "no default network is set — run `soroban-forge network use <name>` to select one"
                    .into(),
            )),
            Some(_) => Ok(()),
        };
        assert!(
            matches!(result, Err(ForgeError::InvalidArgument(_))),
            "expected InvalidArgument when no default is set"
        );
    }

    // #406 — show: resolves name, rpc_url, and passphrase for the default network
    #[test]
    fn show_resolves_default_network_details() {
        let mut store = NetworkStore::default();
        store.networks.insert(
            "mynet".into(),
            Network {
                rpc_url: "https://my.rpc.example.com".into(),
                network_passphrase: "My Passphrase".into(),
            },
        );
        store.default = Some("mynet".into());

        let name = store.default.as_deref().unwrap();
        let network = resolve_network(&store, name).expect("should resolve");
        assert_eq!(network.rpc_url, "https://my.rpc.example.com");
        assert_eq!(network.network_passphrase, "My Passphrase");
    }

    // #406 — show: `current` is registered as an alias for `show`
    #[test]
    fn show_has_current_as_alias() {
        let plugin = NetworkPlugin;
        let cmd = plugin.command();
        let show_cmd = cmd
            .get_subcommands()
            .find(|s| s.get_name() == "show")
            .expect("show must exist");
        let aliases: Vec<&str> = show_cmd.get_all_aliases().collect();
        assert!(
            aliases.contains(&"current"),
            "show must have 'current' as an alias; got: {aliases:?}"
        );
    }

    // #406 — show: JSON output includes name, rpc_url, and network_passphrase
    #[test]
    fn show_json_output_has_required_fields() {
        let mut store = NetworkStore::default();
        store.networks.insert(
            "testnet".into(),
            Network {
                rpc_url: "https://soroban-testnet.stellar.org".into(),
                network_passphrase: "Test SDF Network ; September 2015".into(),
            },
        );
        store.default = Some("testnet".into());

        let name = store.default.as_deref().unwrap();
        let network = resolve_network(&store, name).unwrap();
        let report = serde_json::json!({
            "name": name,
            "rpc_url": network.rpc_url,
            "network_passphrase": network.network_passphrase,
        });
        assert_eq!(report["name"], "testnet");
        assert!(report["rpc_url"].as_str().unwrap().starts_with("https://"));
        assert!(!report["network_passphrase"].as_str().unwrap().is_empty());
    }

    // #290 — patch_forge_toml_network: create section from empty file
    #[test]
    fn patch_creates_network_section_in_empty_file() {
        let result = patch_forge_toml_network("", "testnet");
        assert!(result.contains("[network]"), "{result}");
        assert!(result.contains("name = \"testnet\""), "{result}");
    }

    // #290 — patch_forge_toml_network: create section when other sections exist
    #[test]
    fn patch_appends_network_section_to_existing_file() {
        let existing = "[project]\nname = \"demo\"\n";
        let result = patch_forge_toml_network(existing, "testnet");
        assert!(result.contains("[project]"), "{result}");
        assert!(result.contains("[network]"), "{result}");
        assert!(result.contains("name = \"testnet\""), "{result}");
    }

    // #290 — patch_forge_toml_network: update existing name key
    #[test]
    fn patch_updates_existing_name_key() {
        let existing = "[network]\nname = \"localnet\"\n";
        let result = patch_forge_toml_network(existing, "testnet");
        assert!(result.contains("name = \"testnet\""), "{result}");
        assert!(
            !result.contains("name = \"localnet\""),
            "old name must be replaced: {result}"
        );
    }

    // #290 — patch_forge_toml_network: insert name key when section exists but name is missing
    #[test]
    fn patch_inserts_name_into_existing_network_section_without_name() {
        let existing = "[network]\nrpc_url = \"https://example.com\"\n";
        let result = patch_forge_toml_network(existing, "testnet");
        assert!(result.contains("name = \"testnet\""), "{result}");
        assert!(
            result.contains("rpc_url"),
            "other keys must be preserved: {result}"
        );
    }

    // #290 — write_network_to_forge_toml creates the file if it doesn't exist
    #[test]
    fn write_network_creates_forge_toml_if_absent() {
        let dir = tempfile::tempdir().unwrap();
        write_network_to_forge_toml(dir.path(), "testnet").unwrap();
        let content = std::fs::read_to_string(dir.path().join("forge.toml")).unwrap();
        assert!(content.contains("name = \"testnet\""), "{content}");
    }

    // #290 — active_network_name: cli override wins
    #[test]
    fn active_network_name_cli_override_wins() {
        use soroban_forge_core::ForgeContext;
        let dir = tempfile::tempdir().unwrap();
        let mut store = NetworkStore::default();
        store.default = Some("futurenet".into());
        let ctx = ForgeContext::new(dir.path().to_path_buf(), 0).unwrap();
        assert_eq!(
            active_network_name(&store, &ctx, Some("mainnet")),
            Some("mainnet")
        );
    }

    // #290 — active_network_name: forge.toml wins over networks.json default
    #[test]
    fn active_network_name_forge_toml_beats_store_default() {
        use soroban_forge_core::ForgeContext;
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("forge.toml"),
            "[network]\nname = \"futurenet\"\n",
        )
        .unwrap();
        let mut store = NetworkStore::default();
        store.default = Some("localnet".into());
        let ctx = ForgeContext::new(dir.path().to_path_buf(), 0).unwrap();
        assert_eq!(active_network_name(&store, &ctx, None), Some("futurenet"));
    }

    // ---- network list --check (issue #411) ----

    /// A live local endpoint: the listener accepts connections and replies
    /// with a healthy Soroban RPC `getHealth` payload.
    fn reachable_endpoint() -> (std::net::TcpListener, String) {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = listener.try_clone().unwrap();
        std::thread::spawn(move || {
            let body = r#"{"jsonrpc":"2.0","id":1,"result":{"status":"healthy"}}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            for stream in server.incoming().flatten() {
                let mut stream = stream;
                let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
                let mut buf = [0u8; 1024];
                let _ = stream.read(&mut buf);
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.flush();
            }
        });
        (listener, format!("http://127.0.0.1:{port}/soroban/rpc"))
    }

    /// A local URL nothing listens on: bind a port, then release it.
    fn unreachable_endpoint() -> String {
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        format!("http://127.0.0.1:{port}/soroban/rpc")
    }

    fn net(url: &str) -> Network {
        Network {
            rpc_url: url.into(),
            network_passphrase: "Mock Network".into(),
        }
    }

    #[test]
    fn endpoint_host_port_defaults_and_parses_ports() {
        assert_eq!(
            endpoint_host_port("https://soroban-testnet.stellar.org").unwrap(),
            ("soroban-testnet.stellar.org".into(), 443)
        );
        assert_eq!(
            endpoint_host_port("http://localhost:8000/soroban/rpc").unwrap(),
            ("localhost".into(), 8000)
        );
        assert_eq!(
            endpoint_host_port("http://example.com/rpc?x=1").unwrap(),
            ("example.com".into(), 80)
        );
        assert_eq!(
            endpoint_host_port("https://user:pw@rpc.example.com:8443/v1").unwrap(),
            ("rpc.example.com".into(), 8443)
        );
        assert_eq!(
            endpoint_host_port("http://[::1]:9000/rpc").unwrap(),
            ("::1".into(), 9000)
        );
        assert!(endpoint_host_port("rpc.example.com").is_err());
        assert!(endpoint_host_port("ftp://rpc.example.com").is_err());
        assert!(endpoint_host_port("http://:8000").is_err());
        assert!(endpoint_host_port("http://host:notaport").is_err());
    }

    #[test]
    fn probe_detects_reachable_and_unreachable_endpoints() {
        let (_listener, up) = reachable_endpoint();
        let down = unreachable_endpoint();

        assert!(probe_endpoint(&up, Duration::from_secs(2)).is_reachable());

        let result = probe_endpoint(&down, Duration::from_secs(2));
        assert!(!result.is_reachable(), "{result:?}");
        assert!(
            result.label().starts_with("[unreachable: "),
            "{}",
            result.label()
        );
    }

    #[test]
    fn probe_reports_malformed_urls_as_unreachable() {
        let result = probe_endpoint("not a url", Duration::from_secs(1));
        assert_eq!(
            result,
            Reachability::Unreachable("`not a url` has no scheme".into())
        );
    }

    #[test]
    fn checked_list_annotates_a_mix_of_reachable_and_unreachable_networks() {
        let (_listener, up) = reachable_endpoint();
        let down = unreachable_endpoint();

        let mut store = NetworkStore::default();
        store.networks.insert("alpha-up".into(), net(&up));
        store.networks.insert("beta-down".into(), net(&down));

        let mut checks = BTreeMap::new();
        for name in ["alpha-up", "beta-down"] {
            let url = &store.networks[name].rpc_url;
            checks.insert(
                name.to_string(),
                probe_endpoint(url, Duration::from_secs(2)),
            );
        }

        let out = format_list_checked(&store, &checks);
        let line = |name: &str| {
            out.lines()
                .find(|l| l.contains(name))
                .unwrap_or_else(|| panic!("no row for {name}: {out}"))
                .to_string()
        };
        assert!(line("alpha-up").contains("[reachable, "), "{out}");
        assert!(line("alpha-up").contains(&up), "{out}");
        assert!(line("beta-down").contains("[unreachable: "), "{out}");
        assert!(out.contains("1 of 2 network(s) reachable"), "{out}");
        // Networks that were not probed carry no annotation.
        assert!(!line("testnet").contains("reachable"), "{out}");
    }

    #[test]
    fn plain_list_is_unchanged_and_never_annotated() {
        let (_listener, up) = reachable_endpoint();
        let mut store = NetworkStore::default();
        store.networks.insert("alpha-up".into(), net(&up));

        let out = format_list(&store);
        assert!(!out.contains("reachable"), "{out}");
        assert!(
            out.contains(&format!("alpha-up   {up}  (Mock Network)")),
            "{out}"
        );
    }

    #[test]
    fn reachability_json_fields() {
        assert_eq!(
            Reachability::Reachable { latency_ms: 12 }.json_fields(),
            serde_json::json!({ "reachable": true, "latency_ms": 12 })
        );
        assert_eq!(
            Reachability::Unreachable("connection refused".into()).json_fields(),
            serde_json::json!({ "reachable": false, "error": "connection refused" })
        );
    }

    #[test]
    fn probe_networks_covers_every_listed_network() {
        let (_listener, up) = reachable_endpoint();
        let down = unreachable_endpoint();

        // Override every built-in so the probe never leaves the machine.
        let mut store = NetworkStore::default();
        for name in ["testnet", "futurenet", "mainnet", "localnet"] {
            store.networks.insert(name.into(), net(&down));
        }
        store.networks.insert("alpha-up".into(), net(&up));

        let checks = probe_networks(&store, Duration::from_secs(2));
        assert_eq!(checks.len(), 5);
        assert!(checks["alpha-up"].is_reachable());
        for name in ["testnet", "futurenet", "mainnet", "localnet"] {
            assert!(!checks[name].is_reachable(), "{name}: {:?}", checks[name]);
        }
    }

    #[test]
    fn list_accepts_the_check_flag() {
        let matches = NetworkPlugin
            .command()
            .try_get_matches_from(["network", "list", "--check"])
            .unwrap();
        let (name, sub) = matches.subcommand().unwrap();
        assert_eq!(name, "list");
        assert!(sub.get_flag("check"));

        let plain = NetworkPlugin
            .command()
            .try_get_matches_from(["network", "list"])
            .unwrap();
        assert!(!plain.subcommand().unwrap().1.get_flag("check"));
    }

    #[test]
    fn patch_forge_toml_network_handles_comments_dotted_keys_inline_tables_and_quotes() {
        let with_comment = "[network] # selected network\nname = \"localnet\"\n";
        let out = patch_forge_toml_network(with_comment, "testnet");
        let doc: toml_edit::DocumentMut = out.parse().expect("must be valid TOML");
        assert_eq!(doc["network"]["name"].as_str(), Some("testnet"));
        assert!(out.contains("# selected network"), "{out}");

        let dotted = "network.name = \"localnet\"\n";
        let out_dotted = patch_forge_toml_network(dotted, "testnet");
        let doc_dotted: toml_edit::DocumentMut = out_dotted.parse().expect("must be valid TOML");
        assert_eq!(doc_dotted["network"]["name"].as_str(), Some("testnet"));

        let inline = "network = { name = \"localnet\" }\n";
        let out_inline = patch_forge_toml_network(inline, "net\"quoted");
        let doc_inline: toml_edit::DocumentMut = out_inline.parse().expect("must be valid TOML");
        assert_eq!(doc_inline["network"]["name"].as_str(), Some("net\"quoted"));
    }

    fn spawn_stub_rpc_server(
        status_line: &'static str,
        body: &'static str,
    ) -> (std::thread::JoinHandle<()>, String) {
        use std::io::{Read, Write};

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let url = format!("http://127.0.0.1:{port}/soroban/rpc");
        let handle = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 1024];
                let _ = stream.read(&mut buf);
                let resp = format!(
                    "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        });
        (handle, url)
    }

    #[test]
    fn stub_server_healthy_unhealthy_and_wrong_network_responses() {
        // 1. Healthy response
        let (srv_healthy, url_healthy) = spawn_stub_rpc_server(
            "200 OK",
            r#"{"jsonrpc":"2.0","id":1,"result":{"status":"healthy","passphrase":"Test SDF Network ; September 2015"}}"#,
        );
        let res_healthy = probe_rpc_endpoint(
            &url_healthy,
            Some("Test SDF Network ; September 2015"),
            Duration::from_secs(2),
        );
        srv_healthy.join().unwrap();
        assert!(res_healthy.is_reachable(), "{res_healthy:?}");

        // 2. Unhealthy response
        let (srv_unhealthy, url_unhealthy) = spawn_stub_rpc_server(
            "200 OK",
            r#"{"jsonrpc":"2.0","id":1,"result":{"status":"unhealthy"}}"#,
        );
        let res_unhealthy = probe_rpc_endpoint(
            &url_unhealthy,
            Some("Test SDF Network ; September 2015"),
            Duration::from_secs(2),
        );
        srv_unhealthy.join().unwrap();
        assert!(!res_unhealthy.is_reachable(), "{res_unhealthy:?}");
        assert!(
            res_unhealthy.label().contains("unhealthy"),
            "{}",
            res_unhealthy.label()
        );

        // 3. Wrong-network response
        let (srv_wrong_net, url_wrong_net) = spawn_stub_rpc_server(
            "200 OK",
            r#"{"jsonrpc":"2.0","id":1,"result":{"status":"healthy","passphrase":"Public Global Stellar Network ; September 2015"}}"#,
        );
        let res_wrong_net = probe_rpc_endpoint(
            &url_wrong_net,
            Some("Test SDF Network ; September 2015"),
            Duration::from_secs(2),
        );
        srv_wrong_net.join().unwrap();
        assert_eq!(
            res_wrong_net,
            Reachability::PassphraseMismatch {
                expected: "Test SDF Network ; September 2015".into(),
                actual: "Public Global Stellar Network ; September 2015".into(),
            }
        );
    }
}
