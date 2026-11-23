use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

use clap::Subcommand;
use crust_config::CrustRoot;
use crust_ipc::{IPC_MAGIC, IPC_PROTO_MAJOR, IPC_PROTO_MINOR};
use crust_marketplace::{CORE_API_VERSION, SUPPORTED_IPC_MAJOR, TARGET_ARCH, TARGET_OS};
use serde_json::json;

/// Embedded AI agent skill guide for authoring CrustComP Plugins and Marketplaces.
pub const EMBEDDED_SKILL_MD: &str =
    include_str!("../../../docs/agent-pack/crustcomp-plugin-authoring/SKILL.md");

const SKILL_REL_DIR: &str = "crustcomp-plugin-authoring";

/// `crustcomp agent-pack` subcommands.
#[derive(Debug, Subcommand)]
pub enum AgentPackCommands {
    /// Print the bundled CrustComP Plugin authoring SKILL.md to stdout
    Show,
    /// Export the bundled AI agent skill pack into $CRUSTCOMP_ROOT/share/agent-pack/ (or --out)
    Export {
        /// Target base directory (defaults to $CRUSTCOMP_ROOT/share/agent-pack)
        #[arg(long, value_name = "DIR")]
        out: Option<PathBuf>,
        /// Overwrite an existing SKILL.md file if present
        #[arg(long)]
        force: bool,
    },
}

/// Outcome of exporting the bundled skill pack.
#[derive(Debug, Clone)]
pub struct ExportReport {
    /// Destination `SKILL.md` path.
    pub skill_path: PathBuf,
    /// `true` if the file was written or overwritten; `false` if preserved untouched.
    pub written: bool,
}

/// Execute a `crustcomp agent-pack` subcommand.
pub fn run(root: &CrustRoot, command: AgentPackCommands) -> Result<(), String> {
    match command {
        AgentPackCommands::Show => {
            print!("{EMBEDDED_SKILL_MD}");
            if !EMBEDDED_SKILL_MD.ends_with('\n') {
                println!();
            }
            Ok(())
        }
        AgentPackCommands::Export { out, force } => {
            let report = export_agent_pack(root, out.as_deref(), force)?;
            if report.written {
                println!("Exported agent pack to {}", report.skill_path.display());
            } else {
                println!(
                    "Preserved existing agent pack at {} (pass --force to overwrite)",
                    report.skill_path.display()
                );
            }
            Ok(())
        }
    }
}

/// Ensure `$CRUSTCOMP_ROOT/share/agent-pack/crustcomp-plugin-authoring/SKILL.md` exists without overwriting.
pub fn ensure_default_agent_pack(root: &CrustRoot) -> Result<(), String> {
    let _ = export_agent_pack(root, None, false)?;
    Ok(())
}

/// Export the bundled skill pack into `out_dir` (or `$CRUSTCOMP_ROOT/share/agent-pack`).
pub fn export_agent_pack(
    root: &CrustRoot,
    out_dir: Option<&Path>,
    force: bool,
) -> Result<ExportReport, String> {
    let base_dir = out_dir
        .map(PathBuf::from)
        .unwrap_or_else(|| root.path().join("share").join("agent-pack"));
    let skill_dir = base_dir.join(SKILL_REL_DIR);
    fs::create_dir_all(&skill_dir)
        .map_err(|e| format!("failed to create {}: {e}", skill_dir.display()))?;

    let skill_path = skill_dir.join("SKILL.md");
    if force {
        let tmp = skill_dir.join("SKILL.md.tmp");
        {
            let mut file = File::create(&tmp)
                .map_err(|e| format!("failed to create {}: {e}", tmp.display()))?;
            file.write_all(EMBEDDED_SKILL_MD.as_bytes())
                .map_err(|e| format!("failed to write {}: {e}", tmp.display()))?;
            file.sync_all()
                .map_err(|e| format!("failed to sync {}: {e}", tmp.display()))?;
        }
        fs::rename(&tmp, &skill_path).map_err(|e| {
            format!(
                "failed to rename {} -> {}: {e}",
                tmp.display(),
                skill_path.display()
            )
        })?;
        return Ok(ExportReport {
            skill_path,
            written: true,
        });
    }

    match OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&skill_path)
    {
        Ok(mut file) => {
            file.write_all(EMBEDDED_SKILL_MD.as_bytes())
                .map_err(|e| format!("failed to write {}: {e}", skill_path.display()))?;
            Ok(ExportReport {
                skill_path,
                written: true,
            })
        }
        Err(err) if err.kind() == ErrorKind::AlreadyExists => Ok(ExportReport {
            skill_path,
            written: false,
        }),
        Err(err) => Err(format!("failed to create {}: {err}", skill_path.display())),
    }
}

/// Structured machine-readable Plugin authoring contract shared with `crustcomp mcp`.
pub fn plugin_contract_json() -> serde_json::Value {
    let magic = String::from_utf8_lossy(&IPC_MAGIC).into_owned();
    json!({
        "crustcomp_api": format!("^{CORE_API_VERSION}"),
        "core_api_version": CORE_API_VERSION,
        "ipc_magic": magic,
        "ipc_proto": format!("{IPC_PROTO_MAJOR}.{IPC_PROTO_MINOR}"),
        "ipc_proto_major": IPC_PROTO_MAJOR,
        "ipc_proto_minor": IPC_PROTO_MINOR,
        "supported_ipc_major": SUPPORTED_IPC_MAJOR,
        "target_os": TARGET_OS,
        "target_arch": TARGET_ARCH,
        "plugin_manifest_fields": [
            "name",
            "version",
            "description",
            "entrypoint",
            "crustcomp_api",
            "ipc_proto",
            "os",
            "arch",
            "dependencies",
            "provides",
            "consumes"
        ],
        "sdk_primitives": [
            "PluginContext",
            "PluginRuntime",
            "PluginHooks",
            "ScopeFilter",
            "ScopeProvider",
            "ScopeRule",
            "ScopedStation",
            "ControlRequest",
            "ControlResponse",
            "log_structured"
        ],
        "verification_commands": [
            "cargo fmt --check",
            "cargo clippy --all-targets -- -D warnings",
            "cargo test",
            "crustcomp plugin pack <plugin_dir>",
            "crustcomp plugin install <archive.tar.zst>"
        ]
    })
}
