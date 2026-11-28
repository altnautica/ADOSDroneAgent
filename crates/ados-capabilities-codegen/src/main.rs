//! Generates the ADOS capability catalog for all three languages from a single
//! `capabilities.toml` source of truth, so the Python agent catalog, the Rust
//! `ados-protocol` catalog, and the two TypeScript GCS catalogs cannot drift.
//! It also turns the committed `schemas/api/*.schema.json` files into the
//! agent API TypeScript types the web apps and Mission Control import, and
//! the vendored MAVLink XML (`vendor/mavlink-definitions/`) into the MAVLink
//! wire tables (`ados-protocol/mavlink-wire.toml` lists the messages).
//!
//! Usage:
//!   cargo run -p ados-capabilities-codegen            # write all targets
//!   cargo run -p ados-capabilities-codegen -- --check # verify, non-zero on drift
//!   cargo run -p ados-capabilities-codegen -- --emit-capabilities-json <path>
//!                                                     # write the JSON catalog only
//!
//! Targets whose repository is not checked out (e.g. the GCS, Extensions,
//! MCP or Android sibling in a standalone agent clone) are skipped.

mod catalog_emit;
mod contracts_emit;
mod ext_mirror;
mod mavlink_emit;
mod paths_emit;
mod routes_emit;
mod schema_kotlin;
mod schema_ts;
mod schema_zod;
mod slots_emit;
mod targets;
mod validate;
mod wfb_emit;

use catalog_emit::{
    emit_python, emit_python_dispatch, emit_rust, emit_rust_dispatch, emit_ts_catalog,
};
use validate::validate_catalog;
use wfb_emit::{emit_python_wfb, emit_rust_wfb};

use paths_emit::{SidecarRow, SocketRow};
use targets::Target;

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use serde::Deserialize;
use sha2::{Digest, Sha256};

#[derive(Debug, Deserialize)]
struct Catalog {
    #[serde(default)]
    agent: Vec<Cap>,
    #[serde(default)]
    gcs: Vec<Cap>,
    #[serde(default)]
    method: Vec<MethodRow>,
}

#[derive(Debug, Deserialize)]
struct Cap {
    id: String,
    label: String,
    description: String,
    category: String,
    risk: String,
    risk_reason: String,
    #[serde(default)]
    enforced: bool,
}

/// One row of the plugin RPC dispatch table: a wire method and the
/// dispatch-level capability the IPC server requires before routing it.
#[derive(Debug, Deserialize)]
struct MethodRow {
    id: String,
    /// The dispatch-level required cap, or `None` when the method is open or
    /// gated inline by its handler.
    #[serde(default)]
    required_cap: Option<String>,
    /// Documents that the method has an inline (payload-derived) gate even
    /// though `required_cap` is `None`; emitted as a flag so a reader can tell
    /// an open method (event surface, ping) from an inline-gated one.
    #[serde(default)]
    inline: bool,
    /// Declares the method intentionally ungated at the dispatch level. A row
    /// must name exactly one of `required_cap`, `inline` or `open`, so a method
    /// added without a gate fails validation instead of shipping open.
    #[serde(default)]
    open: bool,
}

/// The WFB adapter tables, the single source of truth for the radio adapter
/// classification + management-WiFi deny-set shared by the Rust radio service
/// and the Python iw-fallback / mesh adapters.
#[derive(Debug, Deserialize)]
struct WfbTables {
    #[serde(default)]
    compatible: Vec<WfbCompatible>,
    #[serde(default)]
    driver: Vec<WfbDriver>,
    #[serde(default)]
    deny_vendor: Vec<WfbDenyVendor>,
    #[serde(default)]
    deny_driver: Vec<WfbDenyDriver>,
}

#[derive(Debug, Deserialize)]
struct WfbCompatible {
    vid: u16,
    pid: u16,
    label: String,
}

#[derive(Debug, Deserialize)]
struct WfbDriver {
    name: String,
}

#[derive(Debug, Deserialize)]
struct WfbDenyVendor {
    vid: u16,
    #[serde(default)]
    note: String,
}

#[derive(Debug, Deserialize)]
struct WfbDenyDriver {
    prefix: String,
    #[serde(default)]
    note: String,
}

/// The IPC contract + sidecar version registry: the single source of truth for
/// every inter-process wire-contract version integer, every on-disk
/// state-sidecar version and path, and every run-directory socket, so the Rust,
/// Python, and TypeScript sides cannot disagree.
#[derive(Debug, Deserialize)]
struct Contracts {
    #[serde(default)]
    contract: Vec<ContractRow>,
    #[serde(default)]
    sidecar: Vec<SidecarRow>,
    #[serde(default)]
    socket: Vec<SocketRow>,
    profiles: Profiles,
}

/// The canonical agent profile list: every layer's profile union derives from
/// or is asserted against it.
#[derive(Debug, Deserialize)]
struct Profiles {
    values: Vec<String>,
}

/// One versioned inter-process wire contract.
#[derive(Debug, Deserialize)]
struct ContractRow {
    id: String,
    version: u16,
    #[serde(default)]
    wire: Option<String>,
    #[serde(default)]
    transport: Option<String>,
    #[serde(default)]
    status: Option<String>,
    /// The Rust source-of-truth constant, emitted as a provenance comment on the
    /// generated Rust row so a reader can find the constant a version tracks.
    #[serde(default)]
    rust_const: Option<String>,
    #[serde(default)]
    description: Option<String>,
}

const GENERATED_HEADER: &str =
    "ados-capabilities-codegen from capabilities.toml. Do not edit by hand.";

/// The `@generated by` provenance line for files emitted from a different
/// source TOML than `capabilities.toml`.
fn generated_header_for(source: &str) -> String {
    format!("ados-capabilities-codegen from {source}. Do not edit by hand.")
}

/// Escape a string for emission inside a double-quoted string literal. The
/// backslash must be escaped first. Control characters are escaped too, so a
/// stray newline/CR/tab in a catalog value cannot corrupt the generated line;
/// the `\n`/`\r`/`\t` escapes are interpreted identically by Rust, Python, and
/// TypeScript double-quoted strings.
fn esc(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
        .replace('\r', "\\r")
        .replace('\t', "\\t")
}

/// Build the committed manifest that pins each optional (mirror) target's
/// expected-content sha256, keyed by a stable monorepo-relative path so the text
/// is identical regardless of where the tree is checked out. Sorted for
/// determinism. Format: `<hex-sha256>  <relative-path>\n`. `label` names the
/// mirror family in the header comment.
fn mirror_manifest(targets: &[Target], monorepo: &Path, label: &str) -> String {
    let mut lines: Vec<String> = targets
        .iter()
        .filter(|t| t.optional)
        .map(|t| {
            let rel = t
                .path
                .strip_prefix(monorepo)
                .unwrap_or(&t.path)
                .to_string_lossy()
                .replace('\\', "/");
            let digest = hex::encode(Sha256::digest(t.content.as_bytes()));
            format!("{digest}  {rel}")
        })
        .collect();
    lines.sort();
    let mut out = format!(
        "# GENERATED by ados-capabilities-codegen. sha256 of each {label}-mirror\n\
         # target's expected content, so agent-only CI catches a mirror that was\n\
         # never regenerated. Do not edit by hand; run the codegen.\n",
    );
    for l in lines {
        out.push_str(&l);
        out.push('\n');
    }
    out
}

/// Compare (`check`) or write one manifest file. Returns true on drift.
fn sync_manifest(path: &Path, expected: &str, check: bool) -> bool {
    if check {
        let current = std::fs::read_to_string(path).unwrap_or_default();
        if current != expected {
            eprintln!(
                "DRIFT: {} does not match the expected mirror hashes",
                path.display()
            );
            return true;
        }
        eprintln!("ok: {}", path.display());
    } else {
        std::fs::write(path, expected).unwrap_or_else(|e| panic!("write {}: {e}", path.display()));
        eprintln!("wrote: {}", path.display());
    }
    false
}

fn main() -> ExitCode {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let check = argv.iter().any(|a| a == "--check");
    let json_out = match argv.iter().position(|a| a == "--emit-capabilities-json") {
        Some(i) => match argv.get(i + 1) {
            Some(p) if !p.starts_with("--") => Some(PathBuf::from(p)),
            _ => {
                eprintln!("--emit-capabilities-json expects a path");
                return ExitCode::from(2);
            }
        },
        None => None,
    };

    // crates/ados-capabilities-codegen -> crates -> ADOSDroneAgent -> Altnautica
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let workspace = manifest.parent().unwrap().to_path_buf();
    let agent_repo = workspace.parent().unwrap().to_path_buf();
    let monorepo = agent_repo.parent().unwrap().to_path_buf();

    let toml_path = workspace.join("ados-protocol/capabilities.toml");
    let raw = std::fs::read_to_string(&toml_path)
        .unwrap_or_else(|e| panic!("read {}: {e}", toml_path.display()));
    let cat: Catalog = toml::from_str(&raw).expect("parse capabilities.toml");
    if let Err(problems) = validate_catalog(&cat) {
        for p in &problems {
            eprintln!("INVALID capabilities.toml: {p}");
        }
        return ExitCode::FAILURE;
    }

    if let Some(path) = json_out {
        std::fs::write(&path, ext_mirror::emit_capabilities_json(&cat))
            .unwrap_or_else(|e| panic!("write {}: {e}", path.display()));
        eprintln!("wrote: {}", path.display());
        return ExitCode::SUCCESS;
    }

    let wfb_toml_path = workspace.join("ados-protocol/wfb-adapters.toml");
    let wfb_raw = std::fs::read_to_string(&wfb_toml_path)
        .unwrap_or_else(|e| panic!("read {}: {e}", wfb_toml_path.display()));
    let wfb: WfbTables = toml::from_str(&wfb_raw).expect("parse wfb-adapters.toml");

    let contracts_toml_path = workspace.join("ados-protocol/contracts.toml");
    let contracts_raw = std::fs::read_to_string(&contracts_toml_path)
        .unwrap_or_else(|e| panic!("read {}: {e}", contracts_toml_path.display()));
    let contracts: Contracts = toml::from_str(&contracts_raw).expect("parse contracts.toml");
    if let Err(problems) = paths_emit::validate(&contracts.sidecar, &contracts.socket) {
        for p in &problems {
            eprintln!("INVALID contracts.toml: {p}");
        }
        return ExitCode::FAILURE;
    }

    let mav_toml_path = workspace.join("ados-protocol/mavlink-wire.toml");
    let mav_raw = std::fs::read_to_string(&mav_toml_path)
        .unwrap_or_else(|e| panic!("read {}: {e}", mav_toml_path.display()));
    let mav_list: mavlink_emit::WireList =
        toml::from_str(&mav_raw).expect("parse mavlink-wire.toml");
    let mav_table =
        match mavlink_emit::wire_table(&agent_repo.join("vendor/mavlink-definitions"), &mav_list) {
            Ok(t) => t,
            Err(e) => {
                eprintln!("INVALID mavlink-wire.toml: {e}");
                return ExitCode::FAILURE;
            }
        };
    // The agent API modules: the native route table and its body schemas
    // (written by the `ados-control` schema test), the cloud heartbeat and
    // the residual setup status.
    let api = targets::api_modules(&agent_repo);
    let mcp_targets = targets::mcp_targets(&monorepo, &api);
    let android_targets = match targets::android_targets(&agent_repo, &monorepo, &api) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::FAILURE;
        }
    };

    let slots_path = workspace.join("ados-protocol/slots.toml");
    let slots_raw = std::fs::read_to_string(&slots_path)
        .unwrap_or_else(|e| panic!("read {}: {e}", slots_path.display()));
    let slots: slots_emit::Slots = toml::from_str(&slots_raw).expect("parse slots.toml");
    if let Err(problems) = slots_emit::validate(&slots, &cat) {
        for p in &problems {
            eprintln!("INVALID slots.toml: {p}");
        }
        return ExitCode::FAILURE;
    }
    let (slot_targets, sdk_slots) = slots_emit::targets(&workspace, &agent_repo, &monorepo, &slots);

    let mut targets = targets::gcs_and_local_targets(
        &workspace,
        &agent_repo,
        &monorepo,
        &cat,
        &wfb,
        &contracts,
        &targets::MavlinkWire {
            dialect: &mav_list.dialect,
            table: &mav_table,
        },
        &api,
    );
    targets.extend(slot_targets);

    // The manifest JSON Schema (emitted from the Pydantic model by
    // scripts/emit_manifest_schema.py) travels to the plugin SDK byte for
    // byte: its manifest types and the manifest linter read the SDK copy.
    let manifest_schema_path = agent_repo.join("schemas/plugin-manifest.schema.json");
    let manifest_schema = std::fs::read_to_string(&manifest_schema_path)
        .unwrap_or_else(|e| panic!("read {}: {e}", manifest_schema_path.display()));

    // Mirrors in the Extensions and MCP siblings, pinned by their own manifest.
    let ext_targets = vec![
        Target {
            path: monorepo.join("ADOSExtensions/packages/plugin-sdk/src/capabilities.generated.ts"),
            content: ext_mirror::emit_sdk_capabilities(&cat),
            optional: true,
        },
        sdk_slots,
        Target {
            path: monorepo
                .join("ADOSExtensions/packages/plugin-sdk/schema/plugin-manifest.schema.json"),
            content: manifest_schema,
            optional: true,
        },
        Target {
            path: monorepo.join("ADOS-MCP/src/auth/capability-floor.generated.ts"),
            content: ext_mirror::emit_mcp_floor(&cat),
            optional: true,
        },
    ];

    let mut drift = false;
    for t in targets
        .iter()
        .chain(ext_targets.iter())
        .chain(android_targets.iter())
        .chain(mcp_targets.iter())
    {
        let parent_exists = t.path.parent().map(Path::exists).unwrap_or(false);
        if t.optional && !parent_exists {
            eprintln!("skip (repo absent): {}", t.path.display());
            continue;
        }
        if check {
            let current = std::fs::read_to_string(&t.path).unwrap_or_default();
            if current != t.content {
                eprintln!("DRIFT: {} is out of date with its source", t.path.display());
                drift = true;
            } else {
                eprintln!("ok: {}", t.path.display());
            }
        } else {
            std::fs::write(&t.path, &t.content)
                .unwrap_or_else(|e| panic!("write {}: {e}", t.path.display()));
            eprintln!("wrote: {}", t.path.display());
        }
    }

    // Self-contained drift guard for the optional GCS-mirror targets.
    //
    // The `.generated.ts` mirrors live in the sibling ADOSMissionControlGCS
    // repo, which agent-only CI does not check out — so the loop above skips
    // them, and a change to capabilities.toml that never regenerated the mirror
    // slips through silently (exactly how contracts.generated.ts once drifted).
    // This manifest is committed INSIDE the agent repo (never optional, always
    // present in CI) and pins the sha256 of each mirror's EXPECTED content. On
    // `--check` we recompute that expected content from the .toml sources right
    // now and compare — no GCS checkout required — so editing a source without
    // rerunning the codegen fails the agent's own CI. It cannot prove the actual
    // committed .ts files match (that is cross-repo), but it makes the "forgot to
    // regenerate the mirror" mistake impossible to commit unnoticed.
    let gcs_manifest = workspace.join("ados-capabilities-codegen/gcs-mirror.sha256");
    drift |= sync_manifest(
        &gcs_manifest,
        &mirror_manifest(&targets, &monorepo, "GCS"),
        check,
    );
    let ext_manifest = workspace.join("ados-capabilities-codegen/ext-mirror.sha256");
    drift |= sync_manifest(
        &ext_manifest,
        &mirror_manifest(&ext_targets, &monorepo, "extension"),
        check,
    );
    let android_manifest = workspace.join("ados-capabilities-codegen/android-mirror.sha256");
    drift |= sync_manifest(
        &android_manifest,
        &mirror_manifest(&android_targets, &monorepo, "Android"),
        check,
    );
    let mcp_manifest = workspace.join("ados-capabilities-codegen/mcp-mirror.sha256");
    drift |= sync_manifest(
        &mcp_manifest,
        &mirror_manifest(&mcp_targets, &monorepo, "MCP"),
        check,
    );

    if check && drift {
        eprintln!(
            "\ncapability catalogs / contract registry are out of sync. Run: cargo run -p ados-capabilities-codegen"
        );
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests;
