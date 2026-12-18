use std::fs;
use std::path::{Path, PathBuf};

use clap::Subcommand;
use crustcomp_sdk::config::CrustRoot;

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
            let unit = render_systemd_unit(root, &exe, user)?;

            match out {
                Some(dir) => {
                    fs::create_dir_all(&dir)
                        .map_err(|e| format!("failed to create {}: {e}", dir.display()))?;
                    let unit_path = dir.join("crustcompd.service");
                    crustcomp_sdk::config::write_file_atomic(&unit_path, unit.as_bytes())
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
pub fn render_systemd_unit(
    root: &CrustRoot,
    crustcomp_bin: &Path,
    user: bool,
) -> Result<String, String> {
    let env_assignment = quote_systemd_arg(
        &format!("CRUSTCOMP_ROOT={}", root.path().to_string_lossy()),
        true,
    )?;
    let bin_str = quote_systemd_arg(&crustcomp_bin.to_string_lossy(), false)?;
    let wanted_by = if user {
        "default.target"
    } else {
        "multi-user.target"
    };

    Ok(format!(
        "\
[Unit]
Description=CrustComP Supervisor Daemon (crustcompd)
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
UMask=0077
Environment={env_assignment}
ExecStart={bin_str} start --foreground
ExecReload={bin_str} reload
ExecStop={bin_str} stop
Restart=on-failure
RestartSec=2

[Install]
WantedBy={wanted_by}
"
    ))
}

fn quote_systemd_arg(raw: &str, force_quote: bool) -> Result<String, String> {
    if raw.chars().any(char::is_control) {
        return Err("systemd unit argument contains forbidden control characters".to_string());
    }
    let spec_escaped = raw.replace('%', "%%");
    if force_quote
        || spec_escaped.chars().any(char::is_whitespace)
        || spec_escaped.contains(['"', '\'', '\\'])
    {
        let quoted = spec_escaped.replace('\\', "\\\\").replace('"', "\\\"");
        Ok(format!("\"{quoted}\""))
    } else {
        Ok(spec_escaped)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn render_systemd_unit_quotes_env_and_escapes_percent_and_exec_paths() {
        let root = CrustRoot::from_path("/var/lib/my crust%root").expect("root");
        let bin = Path::new("/opt/my tools/100%bin/crustcomp");
        let unit = render_systemd_unit(&root, bin, false).expect("render unit");

        assert!(
            unit.contains("UMask=0077"),
            "missing UMask=0077 in unit:\n{unit}"
        );
        assert!(
            unit.contains("Environment=\"CRUSTCOMP_ROOT=/var/lib/my crust%%root\""),
            "unexpected unit:\n{unit}"
        );
        assert!(
            unit.contains("ExecStart=\"/opt/my tools/100%%bin/crustcomp\" start --foreground"),
            "unexpected unit:\n{unit}"
        );
        assert!(
            unit.contains("ExecReload=\"/opt/my tools/100%%bin/crustcomp\" reload"),
            "unexpected unit:\n{unit}"
        );
        assert!(
            unit.contains("ExecStop=\"/opt/my tools/100%%bin/crustcomp\" stop"),
            "unexpected unit:\n{unit}"
        );
    }

    #[test]
    fn render_systemd_unit_escapes_percent_without_spaces() {
        let root = CrustRoot::from_path("/var/lib/100%root").expect("root");
        let bin = Path::new("/usr/local/100%bin/crustcomp");
        let unit = render_systemd_unit(&root, bin, true).expect("render unit");

        assert!(unit.contains("UMask=0077"));
        assert!(
            unit.contains("Environment=\"CRUSTCOMP_ROOT=/var/lib/100%%root\""),
            "unexpected unit:\n{unit}"
        );
        assert!(
            unit.contains("ExecStart=/usr/local/100%%bin/crustcomp start --foreground"),
            "unexpected unit:\n{unit}"
        );
        assert!(unit.contains("WantedBy=default.target"));
    }

    #[test]
    fn render_systemd_unit_rejects_control_characters() {
        let valid_bin = Path::new("/usr/local/bin/crustcomp");
        let valid_root = CrustRoot::from_path("/var/lib/crustcomp").expect("root");

        for bad in [
            "/var/lib/bad\nExecStartPre=/bin/evil",
            "/var/lib/bad\rExecStartPre=/bin/evil",
            "/var/lib/bad\0null",
        ] {
            let bad_root = CrustRoot::from_path(bad).expect("root");
            assert!(
                render_systemd_unit(&bad_root, valid_bin, false).is_err(),
                "must reject control chars in root: {bad:?}"
            );
            assert!(
                render_systemd_unit(&valid_root, Path::new(bad), false).is_err(),
                "must reject control chars in binary path: {bad:?}"
            );
        }
    }
}
