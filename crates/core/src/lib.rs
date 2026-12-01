//! `wow_db2`: read World of Warcraft DB2 (WDC5) client database files in DuckDB,
//! typed and named by WoWDBDefs `.dbd` definitions.

use duckdb_neo::{Result, extension::Extension};

mod columns;
pub mod dbd;
pub mod options;
pub mod read_db2;
pub mod wdc5;

pub const CATEGORY: &str = "wow_db2";

pub fn register(extension: &Extension) -> Result<()> {
    options::register(extension)?;
    read_db2::register(extension)
}
