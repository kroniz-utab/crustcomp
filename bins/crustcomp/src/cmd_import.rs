use std::path::PathBuf;

use clap::Subcommand;
use crustcomp_sdk::config::CrustRoot;
use crustcomp_sdk::config::import::import_seiscomp_with_force;

#[derive(Debug, Subcommand)]
pub enum ImportCommands {
    /// Import legacy SeisComP .cfg, etc/key/ bindings, and etc/inventory/ into $CRUSTCOMP_ROOT
    Seiscomp {
        /// Path to legacy $SEISCOMP_ROOT directory
        #[arg(value_name = "SEISCOMP_ROOT")]
        seiscomp_root: PathBuf,
        /// Overwrite existing plugin overrides, binding profiles and station bindings
        #[arg(long)]
        force: bool,
    },
}

pub fn run(root: &CrustRoot, command: ImportCommands) -> Result<(), String> {
    match command {
        ImportCommands::Seiscomp {
            seiscomp_root,
            force,
        } => {
            let report = import_seiscomp_with_force(&seiscomp_root, root, force)
                .map_err(|e| e.to_string())?;

            println!(
                "Imported SeisComP from {} into {}:",
                seiscomp_root.display(),
                root.path().display()
            );
            println!(
                "  global config: {}",
                if report.global_config_imported {
                    "etc/global.toml (merged)"
                } else {
                    "none (preserved default)"
                }
            );
            println!(
                "  plugin configs ({}): {}",
                report.plugin_configs.len(),
                if report.plugin_configs.is_empty() {
                    "none".to_string()
                } else {
                    report.plugin_configs.join(", ")
                }
            );
            println!("  binding profiles: {}", report.profiles.len());
            println!("  station bindings: {}", report.stations.len());
            println!("  inventory files copied: {}", report.inventory_files.len());

            if !report.warnings.is_empty() {
                println!("Warnings ({}):", report.warnings.len());
                for warning in &report.warnings {
                    println!("  - {warning}");
                }
            }

            Ok(())
        }
    }
}
