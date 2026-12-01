//! `read_db2(path, dbd := NULL)`, and the replacement scan that reads `FROM 'file.db2'`.
//! With a `.dbd` definition columns get their names and types; without one, raw `field_N` integers.

use std::sync::atomic::{AtomicU64, Ordering};

use duckdb_neo::{
    DuckDBType, FromValue, Result, ToValue,
    bind_arguments::BindArguments,
    connection::Context,
    data_chunk::DataChunk,
    error::Error,
    extension::Extension,
    file::{FileBuilder, FileSystem},
    qualified_name::QualifiedName,
    replacement_scan::{ReplacementHandle, ReplacementScanBuilder, ReplacementScanCallbacks, ReplacementType},
    signature::{FunctionDocumentationBuilder, FunctionParameter, SignatureBuilder},
    table_function::{
        BindFunctionHandle, ExecColumnInfo, InitColumnData, TableFunctionBuilder, TableFunctionCallbacks,
    },
};

use crate::{
    CATEGORY,
    columns::{Cell, Column, Out, cell, dbd_columns, raw_columns, sparse_offsets},
    dbd::{self, Kind},
    options::DEFINITIONS,
    wdc5::{Db2, Row},
};

pub const READ_FUNCTION: &str = "read_db2";

fn read_all(fs: &FileSystem<'_>, path: &str) -> Result<Vec<u8>> {
    let file = FileBuilder::new(fs, path)?.read().open()?;
    file.read_at(0, file.size()? as usize)
}

/// A `.dbd` path is used as is; anything else is a definitions directory holding `<stem>.dbd`.
fn definition_path(fs: &FileSystem<'_>, def: &str, path: &str) -> Result<String> {
    if def.to_ascii_lowercase().ends_with(".dbd") {
        return Ok(def.into());
    }
    let base = path.rsplit(['/', '\\']).next().unwrap_or(path);
    let want = format!("{}.dbd", base.rsplit_once('.').map_or(base, |(stem, _)| stem));
    let dir = def.trim_end_matches(['/', '\\']);
    let exact = format!("{dir}/{want}");
    if fs.exists(&exact)? {
        return Ok(exact);
    }
    fs.glob(&format!("{dir}/*.dbd"))?
        .into_iter()
        .find(|p| p.rsplit(['/', '\\']).next().is_some_and(|n| n.eq_ignore_ascii_case(&want)))
        .ok_or_else(|| Error::invalid_input(format!("{READ_FUNCTION}: no {want} in {dir}")))
}

fn cells<'a>(db: &'a Db2, rows: &'a [Row], offsets: &'a [Vec<usize>], c: &'a Column) -> impl Iterator<Item = Cell<'a>> {
    let offsets = move |i: usize| offsets.get(i).map_or(&[][..], Vec::as_slice);
    rows.iter().enumerate().map(move |(i, r)| cell(db, r, c, offsets(i)))
}

struct ReadDb2;

struct ReadDb2Bind {
    db: Db2,
    columns: Vec<Column>,
    slots: Vec<(Kind, u32)>,
}

impl TableFunctionCallbacks for ReadDb2 {
    type BindData = ReadDb2Bind;
    type GlobalState = AtomicU64;
    type LocalState = ();

    fn bind(&self, context: &Context, arguments: BindArguments, bind_handle: BindFunctionHandle<'_>) -> Result<ReadDb2Bind> {
        let path = arguments
            .arg(0)?
            .resolved_value::<String>()?
            .flatten()
            .ok_or_else(|| Error::invalid_input(format!("{READ_FUNCTION}: path must not be NULL")))?;
        let def = match arguments.arg(1)?.resolved_value::<String>()?.flatten() {
            Some(def) => Some(def),
            None => String::from_value(&context.config()?.get_value(DEFINITIONS)?.0)?.filter(|d| !d.is_empty()),
        };
        let fail = |at: &str, e: String| Error::invalid_input(format!("{READ_FUNCTION}: {at}: {e}"));
        let fs = FileSystem::new(context)?;
        let db = Db2::parse(read_all(&fs, &path)?).map_err(|e| fail(&path, e))?;
        let (columns, slots) = match def {
            Some(def) => {
                let def = definition_path(&fs, &def, &path)?;
                let text = String::from_utf8_lossy(&read_all(&fs, &def)?).into_owned();
                let fields = dbd::parse(&text, db.layout_hash).map_err(|e| fail(&def, e))?;
                dbd_columns(&db, &fields).map_err(|e| fail(&def, e))?
            }
            None => (raw_columns(&db).map_err(|e| fail(&path, e))?, Vec::new()),
        };
        for c in &columns {
            let ty = match c.out {
                Out::BigInt => i64::logical_type(context)?,
                Out::UBigInt => u64::logical_type(context)?,
                Out::Float => f32::logical_type(context)?,
                Out::Varchar => String::logical_type(context)?,
            };
            bind_handle.add_result_column(&c.name, &ty)?;
        }
        bind_handle.set_cardinality(db.rows.len(), true)?;
        Ok(ReadDb2Bind { db, columns, slots })
    }

    fn init_global_state(&self, _: &Context, _: &ReadDb2Bind, _: InitColumnData<'_>) -> Result<Option<AtomicU64>> {
        Ok(Some(AtomicU64::new(0)))
    }

    fn init_local_state(
        &self,
        _: &Context,
        _: &ReadDb2Bind,
        _: Option<&AtomicU64>,
        _: InitColumnData<'_>,
    ) -> Result<Option<()>> {
        Ok(None)
    }

    fn progress(&self, _: &Context, bind: &ReadDb2Bind, cursor: Option<&AtomicU64>) -> Result<Option<f64>> {
        let total = bind.db.rows.len().max(1) as f64;
        Ok(cursor.map(|c| (c.load(Ordering::Relaxed) as f64 / total).min(1.0)))
    }

    fn exec(
        &self,
        _: &Context,
        bind: &ReadDb2Bind,
        _: Option<&mut ()>,
        cursor: Option<&AtomicU64>,
        output: &mut DataChunk,
        columns: ExecColumnInfo<'_>,
    ) -> Result<()> {
        let cursor = cursor.ok_or_else(|| Error::internal(format!("{READ_FUNCTION}: missing global state")))?;
        let capacity = output.capacity()?;
        let start = (cursor.fetch_add(capacity as u64, Ordering::SeqCst) as usize).min(bind.db.rows.len());
        let rows = &bind.db.rows[start..(start + capacity).min(bind.db.rows.len())];
        let offsets: Vec<Vec<usize>> = if bind.db.sparse {
            rows.iter().map(|r| sparse_offsets(bind.db.sparse_record(r), &bind.slots)).collect()
        } else {
            Vec::new()
        };
        let cells = |c| cells(&bind.db, rows, &offsets, c);
        for position in 0..columns.count()? {
            let c = &bind.columns[columns.get_column_index(position)?];
            match c.out {
                Out::BigInt => {
                    let mut vector = output.get_vector_at_mut::<i64>(position)?;
                    vector.set_size(rows.len())?;
                    let mut writer = vector.writer()?;
                    for (i, v) in cells(c).enumerate() {
                        let v = match v {
                            Cell::Int(v) => Some(v),
                            Cell::UInt(v) => Some(v as i64),
                            _ => None,
                        };
                        writer.set_option(i, v.as_ref())?;
                    }
                }
                Out::UBigInt => {
                    let mut vector = output.get_vector_at_mut::<u64>(position)?;
                    vector.set_size(rows.len())?;
                    let mut writer = vector.writer()?;
                    for (i, v) in cells(c).enumerate() {
                        let v = match v {
                            Cell::Int(v) => Some(v as u64),
                            Cell::UInt(v) => Some(v),
                            _ => None,
                        };
                        writer.set_option(i, v.as_ref())?;
                    }
                }
                Out::Float => {
                    let mut vector = output.get_vector_at_mut::<f32>(position)?;
                    vector.set_size(rows.len())?;
                    let mut writer = vector.writer()?;
                    for (i, v) in cells(c).enumerate() {
                        writer.set_option(i, if let Cell::Float(f) = v { Some(f) } else { None }.as_ref())?;
                    }
                }
                Out::Varchar => {
                    let mut vector = output.get_vector_at_mut::<String>(position)?;
                    vector.set_size(rows.len())?;
                    let mut writer = vector.writer()?;
                    for (i, v) in cells(c).enumerate() {
                        let s = if let Cell::Str(s) = v { Some(String::from_utf8_lossy(s)) } else { None };
                        writer.set_option(i, s.as_deref())?;
                    }
                }
            }
        }
        Ok(())
    }
}

struct Db2Scan;

impl ReplacementScanCallbacks for Db2Scan {
    fn scan(&self, context: &Context, name: &QualifiedName, handle: ReplacementHandle<'_>) -> Result<()> {
        let name = name.get_view()?;
        if name.catalog.is_some() || name.schema.is_some() || !name.table.to_ascii_lowercase().ends_with(".db2") {
            return Ok(());
        }
        handle.set_reference(ReplacementType::Table(READ_FUNCTION.try_into()?))?;
        handle.add_parameter(name.table.value(context)?)
    }
}

pub(crate) fn register(extension: &Extension) -> Result<()> {
    let docs = FunctionDocumentationBuilder::new()
        .description("Read a WoW DB2 (WDC5) file. dbd names a WoWDBDefs .dbd file or definitions directory (default: the db2_definitions setting); without one, columns are id, field_N and relation.")
        .add_example("Typed", "SELECT * FROM read_db2('GlobalStrings.db2', dbd := 'definitions/')")
        .add_example("By path", "SET db2_definitions = 'definitions/'; FROM 'GlobalStrings.db2'")
        .add_category(CATEGORY);
    TableFunctionBuilder::new(
        READ_FUNCTION,
        SignatureBuilder::new()
            .param(FunctionParameter::new::<String>("path"))
            .param(FunctionParameter::with_default("dbd", None::<String>))
            .documentation(docs),
        ReadDb2,
    )
    .with_projection_pushdown(true)
    .with_progress()
    .register(extension)?;
    ReplacementScanBuilder::new(Db2Scan).register(extension)
}
