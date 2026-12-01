//! Maps DB2 fields to DuckDB columns, from a .dbd layout or as raw integers.

use crate::{
    dbd::{DbdField, Kind},
    wdc5::{Db2, Row, bits_at, cstr, sign_extend},
};

#[derive(Clone, Copy)]
pub(crate) enum Out {
    BigInt,
    UBigInt,
    Float,
    Varchar,
}

#[derive(Clone, Copy)]
pub(crate) enum Source {
    Id,
    Relation,
    /// `slot` is the element's place among the values of a sparse record.
    Field { field: usize, elem: usize, slot: usize },
    Missing,
}

pub(crate) struct Column {
    pub name: String,
    pub out: Out,
    kind: Kind,
    size: u32,
    signed: bool,
    source: Source,
}

pub(crate) enum Cell<'a> {
    Null,
    Int(i64),
    UInt(u64),
    Float(f32),
    Str(&'a [u8]),
}

pub(crate) fn dbd_columns(db: &Db2, fields: &[DbdField]) -> Result<(Vec<Column>, Vec<(Kind, u32)>), String> {
    let inline = fields.iter().filter(|f| f.inline).count();
    if inline != db.fields.len() {
        return Err(format!("the layout has {inline} inline fields but the file has {}", db.fields.len()));
    }
    let (mut columns, mut slots, mut field) = (Vec::new(), Vec::new(), 0);
    for f in fields {
        let out = match f.kind {
            Kind::Int if f.size == 64 && !f.signed => Out::UBigInt,
            Kind::Int => Out::BigInt,
            Kind::Float => Out::Float,
            Kind::Str => Out::Varchar,
        };
        for elem in 0..f.array.max(1) {
            let source = match (f.inline, f.is_id, f.is_relation) {
                (_, true, _) => Source::Id,
                (false, _, true) => Source::Relation,
                (false, _, _) => Source::Missing,
                (true, ..) => Source::Field { field, elem, slot: slots.len() },
            };
            if f.inline {
                slots.push((f.kind, f.size));
            }
            let name = if f.array > 0 { format!("{}_{elem}", f.name) } else { f.name.clone() };
            columns.push(Column { name, out, kind: f.kind, size: f.size, signed: f.signed, source });
        }
        field += usize::from(f.inline);
    }
    Ok((columns, slots))
}

pub(crate) fn raw_columns(db: &Db2) -> Result<Vec<Column>, String> {
    if db.sparse {
        return Err("a sparse (offset map) file needs a .dbd definition".into());
    }
    let int = |name: String, size: u32, signed: bool, source: Source| Column {
        name,
        out: Out::BigInt,
        kind: Kind::Int,
        size,
        signed,
        source,
    };
    let mut columns = vec![int("id".into(), 32, false, Source::Id)];
    for (field, f) in db.fields.iter().enumerate() {
        let (bits, count) = f.shape();
        for elem in 0..count {
            let name = if count > 1 { format!("field_{field}_{elem}") } else { format!("field_{field}") };
            columns.push(int(name, bits, f.storage == 5, Source::Field { field, elem, slot: 0 }));
        }
    }
    if db.has_relations {
        columns.push(int("relation".into(), 32, false, Source::Relation));
    }
    Ok(columns)
}

/// Where each slot of a sparse record starts: strings are NUL-terminated, numbers take their size.
pub(crate) fn sparse_offsets(record: &[u8], slots: &[(Kind, u32)]) -> Vec<usize> {
    let mut at = 0;
    slots
        .iter()
        .map(|&(kind, size)| {
            let start = at;
            at += match kind {
                Kind::Str => cstr(record, at).map_or(1, |s| s.len() + 1),
                Kind::Float => 4,
                Kind::Int => (size / 8) as usize,
            };
            start
        })
        .collect()
}

pub(crate) fn cell<'a>(db: &'a Db2, row: &Row, c: &Column, offsets: &[usize]) -> Cell<'a> {
    let int = |v: u64| {
        let v = if c.size >= 64 { v } else { v & ((1u64 << c.size) - 1) };
        if c.signed { Cell::Int(sign_extend(v, c.size)) } else { Cell::UInt(v) }
    };
    let (field, elem, value) = match c.source {
        Source::Id => return Cell::UInt(row.id.into()),
        Source::Relation => return row.relation.map_or(Cell::Null, |r| Cell::UInt(r.into())),
        Source::Missing => return Cell::Null,
        Source::Field { slot, .. } if db.sparse => {
            let (record, at) = (db.sparse_record(row), offsets[slot]);
            return match c.kind {
                Kind::Str => cstr(record, at).map_or(Cell::Null, Cell::Str),
                Kind::Float => Cell::Float(f32::from_bits(bits_at(record, at * 8, 32) as u32)),
                Kind::Int => int(bits_at(record, at * 8, c.size)),
            };
        }
        Source::Field { field, elem, .. } => (field, elem, db.raw(row, field, elem, c.size)),
    };
    match c.kind {
        Kind::Str => db.string(row, field, elem, value).map_or(Cell::Null, Cell::Str),
        Kind::Float => Cell::Float(f32::from_bits(value as u32)),
        Kind::Int => int(value),
    }
}
