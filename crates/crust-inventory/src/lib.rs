//! Native Inventory parsers (StationXML, SC3ML, Dataless SEED) and `rkyv` mmap cache.

mod config;
mod error;
mod model;
pub mod parsers;
mod store;

pub use config::{InventoryConfig, InventorySourceConfig, ReadMode, SqlInventoryQuery};
pub use error::InventoryError;
pub use model::{
    ArchivedChannel, ArchivedInventorySnapshot, ArchivedNetwork, ArchivedStation, Channel,
    ChannelView, INVENTORY_SCHEMA_VERSION, InventorySnapshot, Network, NetworkView, Station,
    StationView,
};
pub use parsers::{InventoryFormat, detect_format, parse_inventory_bytes, parse_inventory_file};
pub use store::{
    DirectInventory, InventoryReader, MmapInventory, SyncReport, stations_to_json_pretty,
    sync_inventory,
};
