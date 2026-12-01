//! WoWDBDefs `.dbd` parsing: the column types, and the fields of the layout a file uses.

use std::collections::HashMap;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Int,
    Float,
    Str,
}

pub struct DbdField {
    pub name: String,
    pub kind: Kind,
    pub size: u32,
    pub signed: bool,
    /// Element count; 0 for a scalar.
    pub array: usize,
    pub inline: bool,
    pub is_id: bool,
    pub is_relation: bool,
}

pub fn parse(text: &str, layout_hash: u32) -> Result<Vec<DbdField>, String> {
    let mut blocks: Vec<Vec<&str>> = vec![Vec::new()];
    for raw in text.lines() {
        if raw.trim().is_empty() {
            if blocks.last().is_some_and(|b| !b.is_empty()) {
                blocks.push(Vec::new());
            }
            continue;
        }
        let line = raw.split("//").next().unwrap_or("").trim();
        if !line.is_empty() {
            blocks.last_mut().unwrap().push(line);
        }
    }

    let columns = blocks.iter().find(|b| b.first() == Some(&"COLUMNS")).ok_or("no COLUMNS section")?;
    let mut kinds = HashMap::new();
    for line in &columns[1..] {
        let (ty, name) = line.split_once(' ').ok_or_else(|| format!("bad column line: {line}"))?;
        let kind = match ty.split('<').next().unwrap_or(ty) {
            "int" => Kind::Int,
            "float" => Kind::Float,
            "string" | "locstring" => Kind::Str,
            other => return Err(format!("unknown column type {other}")),
        };
        kinds.insert(name.trim().trim_end_matches('?'), kind);
    }

    let want = format!("{layout_hash:08X}");
    let has_layout = |line: &&str| {
        line.strip_prefix("LAYOUT ").is_some_and(|l| l.split(',').any(|h| h.trim().eq_ignore_ascii_case(&want)))
    };
    let block = blocks.iter().find(|b| b.iter().any(has_layout)).ok_or_else(|| format!("no LAYOUT {want}"))?;
    block
        .iter()
        .filter(|l| !["LAYOUT ", "BUILD ", "COMMENT "].iter().any(|p| l.starts_with(p)))
        .map(|l| field(l, &kinds))
        .collect()
}

/// One layout line: `$annotations$Name<u32>[N]`, every part but the name optional.
fn field(line: &str, kinds: &HashMap<&str, Kind>) -> Result<DbdField, String> {
    let (annotations, rest) = line.strip_prefix('$').and_then(|l| l.split_once('$')).unwrap_or(("", line));
    let name = rest[..rest.find(['<', '[']).unwrap_or(rest.len())].trim();
    let kind = *kinds.get(name).ok_or_else(|| format!("{name} is not in COLUMNS"))?;
    let between = |open: char, close: char| rest.split_once(open).and_then(|(_, r)| r.split_once(close)).map(|p| p.0);
    let spec = between('<', '>');
    let bad = || format!("bad field line: {line}");
    let size = spec.map_or(Ok(32), |s| s.trim_start_matches('u').parse()).map_err(|_| bad())?;
    let array = between('[', ']').map_or(Ok(0), str::parse).map_err(|_| bad())?;
    let has = |a: &str| annotations.split(',').any(|x| x.trim() == a);
    Ok(DbdField {
        name: name.into(),
        kind,
        size,
        signed: !spec.is_some_and(|s| s.starts_with('u')),
        array,
        inline: !has("noninline"),
        is_id: has("id"),
        is_relation: has("relation"),
    })
}
