//! The `db2_definitions` setting: the `.dbd` file or definitions directory `read_db2` uses
//! when its `dbd` argument is not given.

use duckdb_neo::{
    DuckDBType, Result, ToValue,
    connection::{Context, SettingScope},
    custom_option::{CustomOptionBuilder, CustomOptionCallbacks},
    extension::Extension,
    value::Value,
};

pub const DEFINITIONS: &str = "db2_definitions";

struct DefinitionsOption;

impl CustomOptionCallbacks for DefinitionsOption {
    fn update(&self, context: &Context, value: Value, _scope: SettingScope, is_reset: bool) -> Result<Value> {
        if is_reset {
            return String::new().value(context);
        }
        Ok(value)
    }
}

pub(crate) fn register(extension: &Extension) -> Result<()> {
    CustomOptionBuilder::new(
        DEFINITIONS,
        "WoWDBDefs .dbd file or definitions directory that read_db2 uses by default",
        String::logical_type(extension)?,
        DefinitionsOption,
    )
    .default_value(String::new().value(extension)?)
    .default_scope(SettingScope::Global)
    .register(extension)
}
