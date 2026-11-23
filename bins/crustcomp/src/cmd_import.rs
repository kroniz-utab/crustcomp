use clap::Subcommand;
use crust_config::CrustRoot;

#[derive(Debug, Subcommand)]
pub enum ImportCommands {
    /// Placeholder until Issue #3 is implemented
    Placeholder,
}

pub fn run(_root: &CrustRoot, command: ImportCommands) -> Result<(), String> {
    match command {
        ImportCommands::Placeholder => Err("import seiscomp not yet implemented".to_string()),
    }
}
