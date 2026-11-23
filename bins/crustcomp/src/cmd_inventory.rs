use clap::Subcommand;
use crust_config::CrustRoot;

#[derive(Debug, Subcommand)]
pub enum InventoryCommands {
    /// Placeholder until Issue #4 is implemented
    Placeholder,
}

pub fn run(_root: &CrustRoot, command: InventoryCommands) -> Result<(), String> {
    match command {
        InventoryCommands::Placeholder => Err("inventory commands not yet implemented".to_string()),
    }
}
