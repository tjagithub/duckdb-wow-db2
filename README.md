# wow_db2: a DuckDB extension for WoW DB2 files

Reads World of Warcraft `.db2` client database files (WDC5) as tables. Column names and types come from
[WoWDBDefs](https://github.com/wowdev/WoWDBDefs) `.dbd` definitions, matched by the file's layout hash.
Built on DuckDB's C API v2 with [duckdb-neo](https://crates.io/crates/duckdb-neo), in Rust only.

## Usage

```sql
LOAD 'build/release/wow_db2.duckdb_extension';

-- Typed columns from a WoWDBDefs definitions directory (or one .dbd file)
SELECT * FROM read_db2('GlobalStrings.db2', dbd := 'WoWDBDefs/definitions/');

-- Or set the definitions once and query files by path
SET db2_definitions = 'WoWDBDefs/definitions/';
SELECT BaseTag, TagText_lang FROM 'GlobalStrings.db2' WHERE Flags & 1;
```

| Feature | Behaviour |
|---|---|
| `read_db2(path, dbd := NULL)` | `dbd` is a `.dbd` file or a directory holding `<stem>.dbd` (case-insensitive) |
| `db2_definitions` setting | default for `dbd`; empty means raw mode |
| `FROM 'x.db2'` | replacement scan to `read_db2` |
| Raw mode (no definitions) | `id`, `field_N` / `field_N_i` integers, `relation`; sparse files need a `.dbd` |
| Types | ints become `BIGINT` (unsigned 64-bit: `UBIGINT`), floats `FLOAT`, strings `VARCHAR` |
| Pushdown | projection pushdown, cardinality and progress |

### Encrypted sections

Sections encrypted with a TACT key that the extractor did not have are zero-filled on disk. `read_db2`
skips them, so those rows are missing. For example, GlobalStrings in build 1.60.1.71139 has one such
section with one row (ID 60308).

## Building

Needs Rust, Python 3 with venv, Make and Git. Clone with `--recurse-submodules`, then:

```sh
make configure   # venv with duckdb and the sqllogictest runner
make release     # build/release/wow_db2.duckdb_extension
make test_release
```

The extension loads only into the DuckDB version it was built for (`TARGET_DUCKDB_VERSION` in the
Makefile, currently v2.0.1). Local builds are unsigned:

```sh
duckdb -unsigned -cmd "LOAD '$PWD/build/release/wow_db2.duckdb_extension';"
```

`make wasm_eh` builds `build/wasm_eh/release/wow_db2.duckdb_extension.wasm`; `scripts/host_wasm_target.py`
serves it for https://shell.duckdb.org/?allowUnsignedExtensions=true.

## Layout

- `crates/core` (`wow_db2_core`): the WDC5 reader (`wdc5.rs`), the `.dbd` parser (`dbd.rs`), column
  decoding (`columns.rs`), the table function and replacement scan (`read_db2.rs`) and the setting (`options.rs`).
- `crates/native` (`wow_db2`): the native `cdylib` entrypoint.
- `crates/wasm` (`wow_db2_wasm`): the Wasm `staticlib` entrypoint.
- `test/sql`: sqllogictests.
