use std::fs;
use std::path::{Path, PathBuf};

use clap::Subcommand;
use crust_config::CrustRoot;

/// `crustcomp systemd` subcommands.
#[derive(Debug, Subcommand)]
pub enum SystemdCommands {
    /// Emit a systemd unit file (crustcompd.service) configured for $CRUSTCOMP_ROOT
    Generate {
        /// Optional output directory to write crustcompd.service into (prints to stdout when omitted)
        #[arg(long, value_name = "DIR")]
        out: Option<PathBuf>,
        /// Emit a user-session unit (WantedBy=default.target instead of multi-user.target)
        #[arg(long)]
        user: bool,
    },
}

/// Execute a `crustcomp systemd` subcommand.
pub fn run(root: &CrustRoot, command: SystemdCommands) -> Result<(), String> {
    match command {
        SystemdCommands::Generate { out, user } => {
            let exe = std::env::current_exe()
                .map_err(|e| format!("failed to resolve current crustcomp executable: {e}"))?;
            let unit = render_systemd_unit(root, &exe, user);

            match out {
                Some(dir) => {
                    fs::create_dir_all(&dir)
                        .map_err(|e| format!("failed to create {}: {e}", dir.display()))?;
                    let unit_path = dir.join("crustcompd.service");
                    crust_config::write_file_atomic(&unit_path, unit.as_bytes())
                        .map_err(|e| e.to_string())?;
                    println!("Wrote systemd unit to {}", unit_path.display());
                }
                None => {
                    print!("{unit}");
                }
            }
            Ok(())
        }
    }
}

/// Render a systemd unit file for `crustcompd` configured with `CRUSTCOMP_ROOT`.
pub fn render_systemd_unit(root: &CrustRoot, crustcomp_bin: &Path, user: bool) -> String {
    let root_str = quote_systemd_value(&root.path().to_string_lossy());
    let bin_str = quote_systemd_exec(&crustcomp_bin.to_string_lossy());
    let wanted_by = if user {
        "default.target"
    } else {
        "multi-user.target"
    };

    format!(
        "\
[Unit]
Description=CrustComP Supervisor Daemon (crustcompd)
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
Environment=CRUSTCOMP_ROOT={root_str}
ExecStart={bin_str} start --foreground
ExecReload={bin_str} reload
ExecStop={bin_str} stop
Restart=on-failure
RestartSec=2

[Install]
WantedBy={wanted_by}
"
    )
}

fn quote_systemd_value(raw: &str) -> String {
    if raw.chars().any(char::is_whitespace) || raw.contains('"') {
        let escaped = raw.replace('\\', "\\\\").replace('"', "\\\"");
        format!("\"{escaped}\"")
    } else {
        raw.to_string()
    }
}

fn quote_systemd_exec(raw: &str) -> String {
    if raw.chars().any(char::is_whitespace) || raw.contains('"') {
        let escaped = raw.replace('\\', "\\\\").replace('"', "\\\"");
        format!("\"{escaped}\"")
    } else {
        raw.to_string()
    }
}
