//! WDC5 (DB2) reader: header, field storage, sections and rows.
//! Field values decode on demand from the bytes kept in [`Db2::data`].

use std::collections::HashMap;

const HEADER_SIZE: usize = 204;
const SECTION_SIZE: usize = 40;

pub struct FieldInfo {
    pub offset_bits: u32,
    pub size_bits: u32,
    pub storage: u32,
    pub arg1: u32,
    pub arg3: u32,
    pub size: i16,
    pub pallet: Vec<u32>,
    pub common: HashMap<u32, u32>,
}

impl FieldInfo {
    /// Element width and count when no `.dbd` describes the field.
    pub fn shape(&self) -> (u32, usize) {
        let bits = (32 - i32::from(self.size)).clamp(1, 64) as u32;
        match self.storage {
            0 => (bits, (self.size_bits / bits).max(1) as usize),
            4 => (32, self.arg3.max(1) as usize),
            _ => (32, 1),
        }
    }
}

pub struct Section {
    pub file_offset: usize,
    pub record_count: usize,
    /// Records in earlier sections; string offsets count from the first section.
    pub first_record: usize,
    pub strings_start: usize,
    pub strings_size: usize,
    pub strings_base: usize,
    pub sparse: Vec<(usize, usize)>,
}

#[derive(Clone, Copy)]
pub struct Row {
    pub id: u32,
    /// The ID common data is keyed on; a copy keeps its source's.
    pub key: u32,
    pub section: usize,
    pub index: usize,
    pub relation: Option<u32>,
}

pub struct Db2 {
    pub data: Vec<u8>,
    pub layout_hash: u32,
    pub sparse: bool,
    pub has_relations: bool,
    pub id_index: usize,
    pub record_size: usize,
    pub fields: Vec<FieldInfo>,
    pub sections: Vec<Section>,
    pub rows: Vec<Row>,
    total_records: usize,
}

struct Pending {
    section: usize,
    ids_at: usize,
    id_count: usize,
    relations: HashMap<u32, u32>,
}

fn u16_at(d: &[u8], o: usize) -> Result<u16, String> {
    d.get(o..o + 2).map(|b| u16::from_le_bytes([b[0], b[1]])).ok_or_else(|| format!("truncated at byte {o}"))
}

fn u32_at(d: &[u8], o: usize) -> Result<u32, String> {
    d.get(o..o + 4)
        .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
        .ok_or_else(|| format!("truncated at byte {o}"))
}

/// Little-endian bit field of up to 64 bits starting at bit `bit`; bytes past the end read as zero.
pub fn bits_at(d: &[u8], bit: usize, size: u32) -> u64 {
    let size = size.min(64);
    let start = bit >> 3;
    let mut buf = [0u8; 16];
    let end = (start + (((bit & 7) + size as usize + 7) >> 3)).min(d.len());
    if start < end {
        buf[..end - start].copy_from_slice(&d[start..end]);
    }
    let raw = (u128::from_le_bytes(buf) >> (bit & 7)) as u64;
    if size == 64 { raw } else { raw & ((1u64 << size) - 1) }
}

pub fn sign_extend(v: u64, bits: u32) -> i64 {
    if bits == 0 || bits >= 64 { v as i64 } else { ((v << (64 - bits)) as i64) >> (64 - bits) }
}

pub fn cstr(d: &[u8], at: usize) -> Option<&[u8]> {
    let rest = d.get(at..)?;
    Some(&rest[..rest.iter().position(|&b| b == 0)?])
}

impl Db2 {
    pub fn parse(data: Vec<u8>) -> Result<Self, String> {
        let d = data.as_slice();
        if d.len() < HEADER_SIZE || &d[0..4] != b"WDC5" {
            return Err("not a WDC5 file".into());
        }
        let rd = |o: usize| u32_at(d, o).map(|v| v as usize);
        let (field_count, record_size) = (rd(140)?, rd(144)?);
        let layout_hash = u32_at(d, 156)?;
        let flags = u16_at(d, 172)?;
        let id_index = usize::from(u16_at(d, 174)?);
        let (storage_size, pallet_size, section_count) = (rd(188)?, rd(196)?, rd(200)?);
        let sparse = flags & 1 != 0;
        let fields_at = HEADER_SIZE + section_count * SECTION_SIZE;
        let storage_at = fields_at + field_count * 4;
        let mut pallet_at = storage_at + storage_size;
        let mut common_at = pallet_at + pallet_size;

        let mut fields = Vec::new();
        for i in 0..storage_size / 24 {
            let o = storage_at + i * 24;
            let (extra, storage) = (rd(o + 4)?, u32_at(d, o + 8)?);
            let mut f = FieldInfo {
                offset_bits: u32::from(u16_at(d, o)?),
                size_bits: u32::from(u16_at(d, o + 2)?),
                storage,
                arg1: u32_at(d, o + 12)?,
                arg3: u32_at(d, o + 20)?,
                size: if i < field_count { u16_at(d, fields_at + i * 4)? as i16 } else { 0 },
                pallet: Vec::new(),
                common: HashMap::new(),
            };
            match storage {
                3 | 4 => {
                    f.pallet = (0..extra / 4).map(|j| u32_at(d, pallet_at + j * 4)).collect::<Result<_, _>>()?;
                    pallet_at += extra;
                }
                2 => {
                    for j in 0..extra / 8 {
                        f.common.insert(u32_at(d, common_at + j * 8)?, u32_at(d, common_at + j * 8 + 4)?);
                    }
                    common_at += extra;
                }
                _ => {}
            }
            fields.push(f);
        }

        let (mut sections, mut pending, mut copies) = (Vec::new(), Vec::new(), Vec::new());
        let (mut total_records, mut strings_base, mut has_relations) = (0, 0, flags & 2 != 0);
        for s in 0..section_count {
            let h = HEADER_SIZE + s * SECTION_SIZE;
            let tact = rd(h)? | rd(h + 4)?;
            let (file_offset, record_count, strings_size) = (rd(h + 8)?, rd(h + 12)?, rd(h + 16)?);
            let (records_end, id_list_size, relation_size) = (rd(h + 20)?, rd(h + 24)?, rd(h + 28)?);
            let (map_count, copy_count) = (rd(h + 32)?, rd(h + 36)?);
            let record_bytes =
                if sparse { records_end.saturating_sub(file_offset) } else { record_count * record_size };
            let zeroed = tact != 0
                && d.get(file_offset..file_offset + record_bytes).is_none_or(|r| r.iter().all(|&b| b == 0));
            let strings_size = if sparse { 0 } else { strings_size };
            let mut section = Section {
                file_offset,
                record_count,
                first_record: total_records,
                strings_start: file_offset + record_bytes,
                strings_size,
                strings_base,
                sparse: Vec::new(),
            };
            total_records += record_count;
            strings_base += strings_size;
            if zeroed {
                sections.push(section);
                continue;
            }
            let ids_at = file_offset + record_bytes + strings_size;
            let mut p = ids_at + id_list_size;
            for j in 0..copy_count {
                copies.push((u32_at(d, p + j * 8)?, u32_at(d, p + j * 8 + 4)?));
            }
            p += copy_count * 8;
            for j in 0..map_count {
                section.sparse.push((rd(p + j * 6)?, usize::from(u16_at(d, p + j * 6 + 4)?)));
            }
            p += map_count * 6;
            if flags & 2 != 0 {
                p += map_count * 4;
            }
            let mut relations = HashMap::new();
            if relation_size > 0 {
                has_relations = true;
                for j in 0..rd(p)? {
                    let e = p + 12 + j * 8;
                    relations.insert(u32_at(d, e + 4)?, u32_at(d, e)?);
                }
            }
            pending.push(Pending { section: s, ids_at, id_count: id_list_size / 4, relations });
            sections.push(section);
        }

        let mut db = Db2 {
            data,
            layout_hash,
            sparse,
            has_relations,
            id_index,
            record_size,
            fields,
            sections,
            rows: Vec::new(),
            total_records,
        };
        let mut seen: HashMap<u32, usize> = HashMap::new();
        let mut rows: Vec<Row> = Vec::new();
        for p in pending {
            for index in 0..db.sections[p.section].record_count {
                let relation = p.relations.get(&(index as u32)).copied();
                let mut row = Row { id: 0, key: 0, section: p.section, index, relation };
                row.id = if index < p.id_count {
                    u32_at(&db.data, p.ids_at + index * 4)?
                } else if sparse {
                    return Err("sparse section without an ID list".into());
                } else {
                    let f = db.fields.get(id_index).ok_or("idIndex is out of range")?;
                    db.raw(&row, id_index, 0, f.shape().0) as u32
                };
                row.key = row.id;
                match seen.get(&row.id) {
                    Some(&at) => rows[at] = row,
                    None => {
                        seen.insert(row.id, rows.len());
                        rows.push(row);
                    }
                }
            }
        }
        for (dst, src) in copies {
            if let Some(&at) = seen.get(&src) {
                rows.push(Row { id: dst, ..rows[at] });
            }
        }
        db.rows = rows;
        Ok(db)
    }

    /// The stored value of one element of a field in a normal (not sparse) record.
    pub fn raw(&self, row: &Row, field: usize, elem: usize, bits: u32) -> u64 {
        let f = &self.fields[field];
        let record = self.sections[row.section].file_offset + row.index * self.record_size;
        let at = record * 8 + f.offset_bits as usize;
        let packed = || bits_at(&self.data, at, f.size_bits);
        let pallet = |i: u64| u64::from(f.pallet.get(i as usize).copied().unwrap_or(0));
        match f.storage {
            0 => bits_at(&self.data, at + elem * bits as usize, bits),
            1 => packed(),
            2 => u64::from(f.common.get(&row.key).copied().unwrap_or(f.arg1)),
            3 => pallet(packed()),
            4 => pallet(packed() * u64::from(f.arg3) + elem as u64),
            5 => sign_extend(packed(), f.size_bits) as u64,
            _ => 0,
        }
    }

    /// A string field: `value` is an offset from the field into the joined string tables.
    pub fn string(&self, row: &Row, field: usize, elem: usize, value: u64) -> Option<&[u8]> {
        let s = &self.sections[row.section];
        let at = (s.first_record + row.index) * self.record_size
            + (self.fields[field].offset_bits / 8) as usize
            + elem * 4
            + value as usize;
        let pos = at.checked_sub(self.total_records * self.record_size)?;
        let t = self.sections.iter().find(|t| (t.strings_base..t.strings_base + t.strings_size).contains(&pos))?;
        cstr(self.data.get(t.strings_start..t.strings_start + t.strings_size)?, pos - t.strings_base)
    }

    pub fn sparse_record(&self, row: &Row) -> &[u8] {
        self.sections[row.section]
            .sparse
            .get(row.index)
            .and_then(|&(offset, size)| self.data.get(offset..offset + size))
            .unwrap_or(&[])
    }
}
