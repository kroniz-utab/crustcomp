use clap::Subcommand;
use crust_config::CrustRoot;

#[derive(Debug, Subcommand)]
pub enum MarketplaceCommands {
    /// Placeholder until Issue #5 is implemented
    Placeholder,
}

#[derive(Debug, Subcommand)]
pub enum PluginCommands {
    /// Placeholder until Issue #5 is implemented
    Placeholder,
}

pub fn run_marketplace(_root: &CrustRoot, command: MarketplaceCommands) -> Result<(), String> {
    match command {
        MarketplaceCommands::Placeholder => {
            Err("marketplace commands not yet implemented".to_string())
        }
    }
}

pub fn run_plugin(_root: &CrustRoot, command: PluginCommands) -> Result<(), String> {
    match command {
        PluginCommands::Placeholder => Err("plugin commands not yet implemented".to_string()),
    }
}
