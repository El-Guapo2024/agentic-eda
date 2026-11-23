//! Load a real KiCad library symbol (a `.kicad_sym` file) into
//! `eda_model::LibSymbol`, so a part's `lib_id` -- explicit (`symbol:` in
//! the intent) or defaulted by kind (`eda_model::resolve_lib_id`) -- comes
//! with its real graphics and real per-pin electrical types instead of a
//! synthesized generic box. Mirrors `footprint_lib.rs` closely: same
//! `Library:Name` id shape, same "found -> parse it, not found -> caller
//! falls back" contract, same sexpr reader.
//!
//! A `.kicad_sym` file is a flat list of `(symbol "Name" ...)` entries (no
//! nesting between *different* parts -- the nesting a single part's own
//! `(symbol "Name_0_1" ...)`/`(symbol "Name_1_1" ...)` sub-blocks show is
//! its own unit/body-style graphics, not another part). One further
//! wrinkle: a symbol may say `(extends "OtherName")`, meaning "same
//! graphics and pins as OtherName, in the same file, only my own
//! properties differ" (this is how KiCad's own library expresses a family
//! of fixed-voltage regulators, `AMS1117-3.3`/`AMS1117-5.0`/... all
//! extending `AP1117-15`) -- resolved here by re-parsing the base symbol
//! from the same file and borrowing its graphics/pins/power flag. A KiCad 10
//! folder library (`Device.kicad_symdir/`, a file per symbol, a parent in
//! another file than the symbol that extends it) is read as the one text its
//! files make (`symbol_lib_dir::read_symbol_library_text`), so "the same
//! file" is the whole folder, as `SCH_IO_KICAD_SEXPR_LIB_CACHE::Load` reads it.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use eda_model::symbol::{AlternateBody, LibPin, LibSymbol, SPoint, SymbolGraphic};
use eda_model::{resolve_lib_id, ConstraintModel};

use crate::sexpr::{self, Sexpr};

/// Environment variable overriding where KiCad's own symbol libraries (a
/// directory of `<Library>.kicad_sym` files or `<Library>.kicad_symdir`
/// folders) live.
pub const SYMBOL_LIBRARY_ROOT_ENV: &str = "EDA_KICAD_SYMBOLS";

/// Where KiCad's standard symbol libraries live: `SYMBOL_LIBRARY_ROOT_ENV`
/// if set, else the installed KiCad's (`kicad_shared_dir`).
pub fn default_symbol_library_root() -> PathBuf {
    if let Ok(p) = std::env::var(SYMBOL_LIBRARY_ROOT_ENV) {
        if !p.is_empty() {
            return PathBuf::from(p);
        }
    }
    crate::footprint_lib::kicad_shared_dir("symbols")
}

/// The library a library name (`"Device"`, `"Regulator_Linear"`) names
/// under `lib_root`: the file `<name>.kicad_sym`, else the folder library
/// `<name>.kicad_symdir` (KiCad 10's form, the only one kicad-symbols ships
/// now; see `symbol_lib_dir`). `None` when neither exists. When both do,
/// the file is the library, as it was before folders were read.
pub fn find_symbol_library_file(lib_root: &Path, lib_name: &str) -> Option<PathBuf> {
    let file = lib_root.join(format!("{lib_name}.{}", crate::SYMBOL_LIB_FILE_EXT));
    if file.is_file() {
        return Some(file);
    }
    let dir = lib_root.join(format!("{lib_name}.{}", crate::SYMBOL_LIB_DIR_EXT));
    dir.is_dir().then_some(dir)
}

/// A parsed `.kicad_sym` file's (or folder library's) whole symbol table,
/// keyed by the bare symbol name (no library prefix) -- cached per absolute
/// path, since a library like `Device.kicad_sym` is large (hundreds of
/// symbols) and resolving several parts from the same library must not
/// re-parse it from scratch each time.
type LibraryTable = HashMap<String, LibSymbol>;

/// Each parsed library with the modification time of the file (or folder library) it was read from (`symbol_library_modified`): a library of the board's own
/// tables is edited, and a changed file is read again.
fn cache() -> &'static Mutex<HashMap<PathBuf, (Option<std::time::SystemTime>, std::sync::Arc<LibraryTable>)>> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, (Option<std::time::SystemTime>, std::sync::Arc<LibraryTable>)>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Resolve `lib_id` (`"Device:R"`) against the real installed libraries
/// under `lib_root`. `None` when the library file does not exist, the
/// symbol is not in it, or the id is not `"Library:Name"` shaped -- any of
/// which just means "no real symbol"; the caller falls back to
/// `eda_model::symbol::builtin` and finally to a synthesized generic box.
pub fn resolve_symbol(lib_root: &Path, lib_id: &str) -> Option<LibSymbol> {
    let (lib_name, symbol_name) = lib_id.split_once(':')?;
    if lib_name.is_empty() || symbol_name.is_empty() {
        return None;
    }
    let path = find_symbol_library_file(lib_root, lib_name)?;
    let table = load_library_table(&path).ok()?;
    // The table is keyed (and each entry's own `lib_id` initially set) by
    // the *bare* name a standalone `.kicad_sym` file uses for its `(symbol
    // "Name" ...)` entries -- unlike an embedded `lib_symbols` block, which
    // already spells each entry `"Library:Name"` (see `sch_import`'s own
    // use of `build_symbol_table`, which needs no such fixup). Restore the
    // fully-qualified id the caller asked for, so a resolved symbol's own
    // `lib_id` always matches how it was looked up.
    let mut sym = table.get(symbol_name).cloned()?;
    sym.lib_id = lib_id.to_string();
    Some(sym)
}

/// Every symbol in one real installed library file (`"Device"` ->
/// `Device:R`, `Device:C`, ...), each with its `lib_id` fixed up to the
/// fully-qualified form (see `resolve_symbol`'s own doc on why the raw
/// table doesn't already have it), sorted by bare name. Empty, not an
/// error, when the library file doesn't exist -- same "no real symbol,
/// caller falls back" contract every other lookup in this module uses.
/// `A`'s symbol chooser is this function's only caller: it needs every
/// symbol a library defines, not just the ones some part's `symbol:`
/// field already resolved one of.
pub fn list_symbols_in_library(lib_root: &Path, lib_name: &str) -> Vec<LibSymbol> {
    let Some(path) = find_symbol_library_file(lib_root, lib_name) else { return Vec::new() };
    list_symbols_in_file(&path, lib_name)
}

/// [`list_symbols_in_library`] for a library whose file (or folder) the caller already knows (the libraries of the board's library tables).
pub fn list_symbols_in_file(path: &Path, lib_name: &str) -> Vec<LibSymbol> {
    let Ok(table) = load_library_table(path) else { return Vec::new() };
    let mut out: Vec<LibSymbol> = table
        .iter()
        .map(|(name, sym)| {
            let mut sym = sym.clone();
            sym.lib_id = format!("{lib_name}:{name}");
            sym
        })
        .collect();
    out.sort_by(|a, b| a.lib_id.cmp(&b.lib_id));
    out
}

/// Every `.kicad_sym` file and `.kicad_symdir` folder directly under
/// `lib_root`, as bare library names (`"Device"`, not `"Device.kicad_sym"`;
/// a name both forms give is listed once) -- what `A`'s symbol
/// chooser treats as "the libraries we already load" when it also wants
/// real installed-library content, not just the hand-ported `builtin`
/// catalog. Empty, not an error, when `lib_root` doesn't exist (the
/// common case in an environment with no real KiCad install -- every
/// caller already treats an empty result the same as "nothing more to
/// offer beyond `builtin`").
pub fn list_symbol_libraries(lib_root: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(lib_root) else { return Vec::new() };
    let mut names: Vec<String> = entries.filter_map(|e| e.ok()).filter_map(|e| crate::symbol_library_name(&e.path())).collect();
    names.sort();
    names.dedup();
    names
}

/// The library at `path` as the editable definitions its symbols are (`eda_model::ir::SymbolLibrarySection`, named by their bare names), cached by the
/// library's stamp as [`load_library_table`] is: what [`library_symbol_of`] flattens.
fn load_library_section(path: &Path) -> Result<std::sync::Arc<eda_model::ir::SymbolLibrarySection>, String> {
    type Sections = HashMap<PathBuf, (Option<std::time::SystemTime>, std::sync::Arc<eda_model::ir::SymbolLibrarySection>)>;
    static CACHE: OnceLock<Mutex<Sections>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let stamp = crate::symbol_library_modified(path);
    if let Some(section) = cache.lock().ok().and_then(|g| g.get(path).filter(|(s, _)| *s == stamp).map(|(_, t)| t.clone())) {
        return Ok(section);
    }
    let text = crate::read_symbol_library_text(path)?;
    let parsed = crate::symbol_import::parse_library_symbols(&text).map_err(|e| format!("{}: {e}", path.display()))?;
    let section = std::sync::Arc::new(eda_model::ir::SymbolLibrarySection { symbols: parsed.symbols, ..Default::default() });
    if let Ok(mut g) = cache.lock() {
        g.insert(path.to_path_buf(), (stamp, section.clone()));
    }
    Ok(section)
}

/// The library symbol `symbol_name` of the library at `path` as the schematic caches it: whole (every field with its place and look, the flags) and flat
/// (`LIB_SYMBOL::Flatten`, what `SCH_SCREEN::Append` puts in the sheet's cache), named `lib_id`. `None` when the library cannot be read or has no such
/// symbol (or the symbol's parent is missing).
fn library_symbol_of(path: &Path, symbol_name: &str, lib_id: &str) -> Option<eda_model::ir::LibrarySymbol> {
    let section = load_library_section(path).ok()?;
    let mut flat = section.flatten(symbol_name).ok()?;
    flat.lib_id = lib_id.to_string();
    Some(flat)
}

/// The symbol table of the library at `path`, a `.kicad_sym` file or a folder library (`read_symbol_library_text`), cached.
fn load_library_table(path: &Path) -> Result<std::sync::Arc<LibraryTable>, String> {
    let stamp = crate::symbol_library_modified(path);
    {
        let guard = cache().lock().unwrap();
        if let Some((s, t)) = guard.get(path) {
            if *s == stamp {
                return Ok(t.clone());
            }
        }
    }
    let text = crate::read_symbol_library_text(path)?;
    let table = parse_symbol_library(&text).map_err(|e| format!("{}: {e}", path.display()))?;
    let table = std::sync::Arc::new(table);
    cache().lock().unwrap().insert(path.to_path_buf(), (stamp, table.clone()));
    Ok(table)
}

/// Parse a whole `.kicad_sym` file's text into a name -> `LibSymbol` table,
/// resolving every `(extends ...)` relationship internally so callers
/// never see one.
pub fn parse_symbol_library(text: &str) -> Result<LibraryTable, String> {
    let mut tree = sexpr::parse(text).map_err(|e| format!("not a valid s-expression file: {e}"))?;
    // a library older than 20250318: its `~` texts empty, as KiCad's parser reads them
    crate::tilde_text::normalize(&mut tree);
    // KiCad 10's bold text (file version 20260826 on, a schematic's and a symbol library's as a board's: measured with kicad-cli's `sch upgrade`), read in the older meaning
    crate::bold_text::normalize(&mut tree);
    let root = tree.as_list().filter(|l| sexpr::tag(l) == Some("kicad_symbol_lib")).ok_or("top-level form is not (kicad_symbol_lib ...); not a KiCad symbol library file")?;
    Ok(build_symbol_table(root))
}

/// Same table-building pass as [`parse_symbol_library`], shared with the
/// `.kicad_sch` reader (`sch_import.rs`) for a schematic's own embedded
/// `(lib_symbols ...)` block -- there each `(symbol ...)`'s name is already
/// a full `"Library:Name"` lib id (that is what a schematic's `lib_symbols`
/// entries are keyed by), rather than a bare name, but the grammar and the
/// `extends` resolution are otherwise identical.
pub(crate) fn build_symbol_table(list: &[Sexpr]) -> LibraryTable {
    // Two passes: first collect every symbol's own raw node (so `extends`
    // can look sideways at a base defined later in the file/block -- KiCad
    // does not require base-before-derived ordering), then build each into
    // a `LibSymbol`, following one level of `extends`.
    let mut raw: HashMap<&str, &[Sexpr]> = HashMap::new();
    for item in sexpr::find_all(list, "symbol") {
        if let Some(name) = sexpr::txt(item, 1) {
            raw.insert(name, item);
        }
    }

    let mut out = HashMap::new();
    for (&name, &item) in &raw {
        out.insert(name.to_string(), build_symbol(name, item, &raw));
    }
    out
}

/// Build one `LibSymbol` from its raw `(symbol "Name" ...)` node, as `LIB_SYMBOL::Flatten` would give it: a derived symbol (`extends`, to any depth) is a copy of its
/// root -- the drawing, the units, the power flag and the pin text options -- with the fields of every symbol on the way down laid over it (a mandatory field with a text of
/// its own replaces the parent's) and the in-BOM and on-board flags of its nearest parent. A parent the file lacks, or a cycle, ends the chain there.
fn build_symbol(name: &str, item: &[Sexpr], raw: &HashMap<&str, &[Sexpr]>) -> LibSymbol {
    // this symbol, its parent, the parent's parent ...
    let mut chain: Vec<&[Sexpr]> = vec![item];
    let mut seen: Vec<&str> = vec![name];
    let mut cur = item;
    while let Some(parent) = sexpr::find(cur, "extends").and_then(|e| sexpr::txt(e, 1)) {
        let Some(&p) = raw.get(parent) else { break };
        if seen.contains(&parent) || chain.len() > 32 {
            break;
        }
        seen.push(parent);
        chain.push(p);
        cur = p;
    }
    let root = *chain.last().expect("a chain has this symbol");
    let nearest = chain.get(1).copied().unwrap_or(item);

    let Bodies { graphics, pins, unit_count, alternate, extra_bodies, body_style_names } = graphics_and_pins(root);
    let power = root.iter().any(|it| it.as_list().is_some_and(|l| sexpr::tag(l) == Some("power")));

    // a mandatory field's text: the nearest symbol that gives it one (an empty text is not an override)
    let prop = |key: &str| -> String {
        chain
            .iter()
            .find_map(|node| {
                sexpr::find_all(node, "property").find(|p| sexpr::txt(p, 1) == Some(key)).and_then(|p| sexpr::txt(p, 2)).filter(|t| !t.is_empty()).map(str::to_string)
            })
            .unwrap_or_default()
    };
    let bool_field = |node: &[Sexpr], key: &str, default: bool| -> bool { sexpr::find(node, key).and_then(|f| sexpr::txt(f, 1)).map(|v| v == "yes").unwrap_or(default) };

    // `(pin_names (offset x) (hide yes))` and `(pin_numbers (hide yes))` (or the bare `hide` of older files)
    let hidden = |node: &[Sexpr]| {
        node.iter().skip(1).any(|c| match c {
            Sexpr::Atom(a) => a == "hide",
            Sexpr::List(l) => sexpr::tag(l) == Some("hide") && sexpr::txt(l, 1).map(|v| v == "yes").unwrap_or(true),
        })
    };
    let pin_names = sexpr::find(root, "pin_names");
    let pin_numbers = sexpr::find(root, "pin_numbers");

    LibSymbol {
        lib_id: name.to_string(),
        graphics,
        pins,
        power,
        in_bom: bool_field(nearest, "in_bom", true),
        on_board: bool_field(nearest, "on_board", true),
        datasheet: prop("Datasheet"),
        description: prop("Description"),
        reference_prefix: prop("Reference"),
        unit_count: unit_count.max(1),
        pin_names_hidden: pin_names.map(hidden).unwrap_or(false),
        pin_numbers_hidden: pin_numbers.map(hidden).unwrap_or(false),
        pin_name_offset_mm: pin_names.and_then(|p| sexpr::find(p, "offset")).and_then(|o| sexpr::num(o, 1)).unwrap_or(eda_model::symbol::DEFAULT_PIN_NAME_OFFSET_MM),
        alternate,
        connectivity: eda_model::symbol::LibConnectivity { extra_bodies, body_style_names, ..connectivity_of(root) },
    }
}

/// Each field's face, colour and pen (`(property "Reference" "R" .. (effects (font (face ..) (size ..) (thickness ..) (color ..)))))`, `parseSchField`), by name,
/// for a field that has one of them (PARITY-sch §87).
fn field_looks_of(node: &[Sexpr]) -> std::collections::BTreeMap<String, eda_model::lib_keep::KeptFieldLooks> {
    let mut out = std::collections::BTreeMap::new();
    for p in sexpr::find_all(node, "property") {
        let Some(name) = sexpr::txt(p, 1) else { continue };
        let Some(font) = sexpr::find(p, "effects").and_then(|e| sexpr::find(e, "font")) else { continue };
        let look = eda_model::lib_keep::KeptFieldLooks {
            font: sexpr::find(font, "face").and_then(|f| sexpr::txt(f, 1)).map(str::to_string),
            color: sexpr::find(font, "color").and_then(crate::sch_extras_io::parse_color).filter(|c| !(c.r == 0 && c.g == 0 && c.b == 0 && c.a == 0)),
            thickness_mm: sexpr::find(font, "thickness").and_then(|t| sexpr::num(t, 1)),
        };
        if !look.is_default() {
            out.insert(name.to_string(), look);
        }
    }
    out
}

/// `(power local)`, `(duplicate_pin_numbers_are_jumpers yes)` and `(jumper_pin_groups ("1" "2") ..)` of a symbol's node (`SCH_IO_KICAD_SEXPR_PARSER::parseLibSymbol`:
/// `T_power`, `T_duplicate_pin_numbers_are_jumpers`, `T_jumper_pin_groups`), each group's numbers sorted as KiCad's `std::set` keeps them.
pub(crate) fn connectivity_of(node: &[Sexpr]) -> eda_model::symbol::LibConnectivity {
    let mut jumper_pin_groups: Vec<Vec<String>> = Vec::new();
    if let Some(groups) = sexpr::find(node, "jumper_pin_groups") {
        for g in groups.iter().skip(1).filter_map(Sexpr::as_list) {
            let mut set: Vec<String> = g.iter().filter_map(Sexpr::text).map(str::to_string).collect();
            set.sort();
            set.dedup();
            jumper_pin_groups.push(set);
        }
    }
    // the pins' `(alternate "name" <type> <shape>)` (`parseSymbol`'s `T_alternate`), by number, from every unit and body style's sub-symbol (r5 D5-H3)
    let mut pin_alternates: std::collections::BTreeMap<String, Vec<eda_model::ir::PinAlternate>> = std::collections::BTreeMap::new();
    let pins = sexpr::find_all(node, "pin").chain(sexpr::find_all(node, "symbol").flat_map(|sub| sexpr::find_all(sub, "pin")));
    for pin in pins {
        let Some(number) = sexpr::find(pin, "number").and_then(|n| sexpr::txt(n, 1)) else { continue };
        let alts = crate::symbol_import::pin_alternates(pin);
        if !alts.is_empty() {
            pin_alternates.entry(number.to_string()).or_insert(alts);
        }
    }
    // a unit's `(unit_name "..")` (`parseSymbol`'s `T_unit_name`: `symbol->GetUnitDisplayNames()[m_unit] = FromUTF8()`), by its sub-symbol's unit (r6 B6-H1)
    let unit_names = sexpr::find_all(node, "symbol")
        .filter_map(|sub| Some((unit_and_style_of_subname(sexpr::txt(sub, 1)?).0, sexpr::find(sub, "unit_name").and_then(|n| sexpr::txt(n, 1))?.to_string())))
        .collect();
    // the user fields (`T_property` beyond the mandatory five and the `ki_` keys), which the cache writes back
    let user_fields = sexpr::find_all(node, "property")
        .filter_map(|p| Some((sexpr::txt(p, 1)?.to_string(), sexpr::txt(p, 2).unwrap_or("").to_string())))
        .filter(|(name, _)| !eda_model::sym_fields::is_mandatory_field(name) && !name.starts_with("ki_"))
        .collect();
    // `ki_keywords` and `ki_fp_filters` (`parseProperty`: the keywords and the footprint filters, not fields), which the cache writes back (r7 H3)
    let ki = |name: &str| sexpr::find_all(node, "property").find(|p| sexpr::txt(p, 1) == Some(name)).and_then(|p| sexpr::txt(p, 2)).unwrap_or("").to_string();
    // the text boxes of the unit and body style sub-symbols (`parseSymbolTextBox`, of the sub-symbol's unit and style; one of a body style above the count is not drawn, as
    // `graphics_and_pins` has it, and one private to the Symbol Editor is not drawn on a sheet), which a placed symbol writes its text in and the cache writes back
    let text_boxes = sexpr::find_all(node, "symbol")
        .filter_map(|sub| Some((sub, unit_and_style_of_subname(sexpr::txt(sub, 1)?))))
        .filter(|(_, (_, style))| *style <= declared_body_styles(node).map_or(2, |n| if n.is_empty() { 2 } else { n.len() as u32 }))
        .flat_map(|(sub, (unit, style))| sexpr::find_all(sub, "text_box").filter_map(move |t| crate::symbol_import::text_box(t, unit, style)))
        .filter(|t| !t.is_private())
        .collect();
    // the pins' text sizes where either is not 50 mil (`parseSymbolPin`: `(name .. (effects (font (size ..))))`, `(number ..)`; UI-LEFT-3 S3-22), by number, the first
    let mut pin_text_sizes: std::collections::BTreeMap<String, (f64, f64)> = std::collections::BTreeMap::new();
    let font_size = |n: &[Sexpr]| sexpr::find(n, "effects").and_then(|e| sexpr::find(e, "font")).and_then(|f| sexpr::find(f, "size")).and_then(|s| sexpr::num(s, 1));
    for pin in sexpr::find_all(node, "pin").chain(sexpr::find_all(node, "symbol").flat_map(|sub| sexpr::find_all(sub, "pin"))) {
        let Some(number) = sexpr::find(pin, "number") else { continue };
        let Some(num) = sexpr::txt(number, 1) else { continue };
        let sizes = (sexpr::find(pin, "name").and_then(font_size).unwrap_or(1.27), font_size(number).unwrap_or(1.27));
        if (sizes.0 - 1.27).abs() > 1e-9 || (sizes.1 - 1.27).abs() > 1e-9 {
            pin_text_sizes.entry(num.to_string()).or_insert(sizes);
        }
    }
    eda_model::symbol::LibConnectivity {
        pin_text_sizes,
        // `(in_pos_files no)`: "Exclude from position files" (UI-LEFT-3 S3-22)
        exclude_from_pos_files: sexpr::find(node, "in_pos_files").and_then(|p| sexpr::txt(p, 1)) == Some("no"),
        unit_names,
        user_fields,
        keywords: ki("ki_keywords"),
        fp_filters: ki("ki_fp_filters"),
        value: ki("Value"),
        footprint: ki("Footprint"),
        power_local: sexpr::find(node, "power").and_then(|p| sexpr::txt(p, 1)) == Some("local"),
        duplicate_pin_numbers_are_jumpers: sexpr::find(node, "duplicate_pin_numbers_are_jumpers").and_then(|p| sexpr::txt(p, 1)) == Some("yes"),
        jumper_pin_groups,
        pin_alternates,
        text_boxes,
        // the shapes' looks and the private ones (PARITY-sch §87), of the body styles a symbol is drawn in
        shape_looks: sexpr::find_all(node, "symbol")
            .filter_map(|sub| sexpr::txt(sub, 1).map(|n| (sub, unit_and_style_of_subname(n))))
            .filter(|(_, (_, style))| *style <= 2)
            .flat_map(|(sub, (unit, style))| sub_symbol_looks(sub, unit, style))
            .collect(),
        // the texts' justification, face, colour, pen and hidden flag (UI-LEFT-3 S3-5), of the body styles a symbol is drawn in
        text_looks: sexpr::find_all(node, "symbol")
            .filter_map(|sub| sexpr::txt(sub, 1).map(|n| (sub, unit_and_style_of_subname(n))))
            .filter(|(_, (_, style))| *style <= declared_body_styles(node).map_or(2, |n| if n.is_empty() { 2 } else { n.len() as u32 }))
            .flat_map(|(sub, (unit, _))| sub_symbol_text_looks(sub, unit))
            .collect(),
        field_looks: field_looks_of(node),
        ..Default::default()
    }
}

/// The looks of the texts of one `(symbol "Name_<unit>_<style>" ...)` sub-block ([`eda_model::symbol::TextLook`], UI-LEFT-3 S3-5), each with the text
/// [`sub_symbol_items`] reads of it; a private text is drawn on no sheet and has none.
fn sub_symbol_text_looks(sub: &[Sexpr], unit: u32) -> Vec<eda_model::symbol::TextLook> {
    sexpr::find_all(sub, "text")
        .filter(|t| !matches!(t.get(1), Some(Sexpr::Atom(a)) if a == "private"))
        .filter_map(|t| {
            let wrapped = [Sexpr::List(t.to_vec())];
            let graphic = sub_symbol_items(&wrapped, unit).0.into_iter().next()?;
            crate::symbol_import::text_look(t, graphic)
        })
        .collect()
}

/// What one symbol's raw node draws: the normal body style (the `Name_<unit>_0` sub-blocks every style shares and the `Name_<unit>_1` ones), the second one
/// (the "De Morgan" alternate, or a symbol's second custom style) and every further custom one (KiCad 25ec2335's `GetBodyStyleCount()` styles), and the
/// highest unit index seen.
struct Bodies {
    graphics: Vec<SymbolGraphic>,
    pins: Vec<LibPin>,
    unit_count: u32,
    alternate: Option<Box<AlternateBody>>,
    extra_bodies: Vec<AlternateBody>,
    body_style_names: Vec<String>,
}

/// `(body_styles demorgan)` / `(body_styles "Front" "Side" ..)` of a symbol's node (`SCH_IO_KICAD_SEXPR_PARSER::parseBodyStyles`): `Some(names)`, empty for De Morgan;
/// `None` when the symbol declares none.
fn declared_body_styles(item: &[Sexpr]) -> Option<Vec<String>> {
    let node = sexpr::find(item, "body_styles")?;
    if node.iter().skip(1).any(|c| matches!(c, Sexpr::Atom(a) if a == "demorgan")) {
        return Some(Vec::new());
    }
    Some(node.iter().skip(1).filter_map(Sexpr::text).map(str::to_string).collect())
}

/// Every graphic/pin across every unit/body-style sub-block of one symbol's own raw
/// node (`(symbol "Name_0_1" ...)`, `(symbol "Name_1_1" ...)`, `(symbol "Name_1_2" ...)`, ...), split by body style the way KiCad reads them
/// (`SCH_IO_KICAD_SEXPR_PARSER::parseSymbol`: the second number of the sub-symbol's name is the body style of every item inside it, 0 for all of them),
/// plus the highest unit index seen. The number of body styles is the declared one (`(body_styles ..)`: 2 for De Morgan, one per custom name), else -- a
/// file from before the declaration (KiCad 25ec2335 `parseLibSymbol`: "only infer De Morgan when nothing was declared") -- 2 when a sub-block is of a style
/// above 1 (`HasLegacyAlternateBodyStyle`); a sub-block of a style above the count is not drawn (`PruneBodyStyleDrawItems( GetBodyStyleCount() )`).
fn graphics_and_pins(item: &[Sexpr]) -> Bodies {
    let declared = declared_body_styles(item);
    let mut by_style: std::collections::BTreeMap<u32, (Vec<SymbolGraphic>, Vec<LibPin>)> = std::collections::BTreeMap::new();
    let mut shared = (Vec::new(), Vec::new());
    let mut legacy_alt = false;
    let mut max_unit = 1u32;
    for sub in sexpr::find_all(item, "symbol") {
        let Some(sub_name) = sexpr::txt(sub, 1) else { continue };
        let (unit, style) = unit_and_style_of_subname(sub_name);
        max_unit = max_unit.max(unit);
        let block = sub_symbol_items(sub, unit);
        legacy_alt |= style >= 2;
        let slot = if style == 0 { &mut shared } else { by_style.entry(style).or_default() };
        slot.0.extend(block.0);
        slot.1.extend(block.1);
    }
    let count: u32 = match &declared {
        Some(names) if names.is_empty() => 2,
        Some(names) => (names.len() as u32).max(1),
        None if legacy_alt => 2,
        None => 1,
    };
    // each body: the items every style draws (`_0`), then its own
    let mut body = |style: u32| {
        let own = by_style.remove(&style).unwrap_or_default();
        let mut g = shared.0.clone();
        g.extend(own.0);
        let mut p = shared.1.clone();
        p.extend(own.1);
        (g, p)
    };
    let normal = body(1);
    let alternate = (count >= 2).then(|| {
        let (g, p) = body(2);
        Box::new(AlternateBody::new(g, p))
    });
    let extra_bodies = (3..=count).map(|s| {
        let (g, p) = body(s);
        AlternateBody::of_style(s, g, p)
    }).collect();
    Bodies { graphics: normal.0, pins: normal.1, unit_count: max_unit, alternate, extra_bodies, body_style_names: declared.unwrap_or_default() }
}

/// The looks of the shapes of one `(symbol "Name_<unit>_<style>" ...)` sub-block ([`eda_model::symbol::ShapeLook`], PARITY-sch §87): each shape's fill
/// (`parseFill`), line style and colour (`STROKE_PARAMS`), hatch, fill colour and a rectangle's `(radius ..)` (`parseSymbolRectangle`), and the shapes private
/// to the Symbol Editor, of body style `style`, with the graphic [`sub_symbol_items`] reads of each.
fn sub_symbol_looks(sub: &[Sexpr], unit: u32, style: u32) -> Vec<eda_model::symbol::ShapeLook> {
    let mut out = Vec::new();
    for tag in ["rectangle", "polyline", "circle", "arc"] {
        for item in sexpr::find_all(sub, tag) {
            // the shape as `sub_symbol_items` reads it (a private one too, by reading it without its keyword)
            let plain: Vec<Sexpr> = item.iter().enumerate().filter(|(i, c)| !(*i == 1 && matches!(c, Sexpr::Atom(a) if a == "private"))).map(|(_, c)| c.clone()).collect();
            let wrapped = [Sexpr::List(plain)];
            let Some(graphic) = sub_symbol_items(&wrapped, unit).0.into_iter().next() else { continue };
            let looks = crate::symbol_import::graphic_looks(item).unwrap_or_default();
            let body_style = if looks.private { style } else { 0 };
            out.extend(eda_model::symbol::ShapeLook::of(graphic, body_style, crate::symbol_import::fill_of(item), crate::symbol_import::stroke_type(item), looks));
        }
    }
    // a text box's border and fill (the rectangle `sub_symbol_items` draws it with): its fill, line style and border and fill colours (`parseSymbolTextBox`, UI-LEFT-3
    // S3-8); a private one is drawn on no sheet
    for item in sexpr::find_all(sub, "text_box").filter(|t| !matches!(t.get(1), Some(Sexpr::Atom(a)) if a == "private")) {
        let wrapped = [Sexpr::List(item.to_vec())];
        let Some(graphic) = sub_symbol_items(&wrapped, unit).0.into_iter().next() else { continue };
        let Some(eda_model::ir::LibrarySymbolGraphic::TextBox { fill, stroke_color, fill_color, .. }) = crate::symbol_import::text_box(item, unit, style) else { continue };
        let looks = eda_model::lib_keep::KeptGraphicLooks { stroke_color, fill_color, ..Default::default() };
        out.extend(eda_model::symbol::ShapeLook::of(graphic, 0, fill, crate::symbol_import::stroke_type(item), looks));
    }
    out
}

/// The graphics and pins of one `(symbol "Name_<unit>_<style>" ...)` sub-block, all of unit `unit`. A shape, text or text box private to the Symbol Editor
/// (`(rectangle private ..)`, `(text private "..")`) is not drawn on a sheet (`SCH_PAINTER::draw`: `if( aItem->IsPrivate() && !m_schSettings.m_IsSymbolEditor ) return`).
fn sub_symbol_items(sub: &[Sexpr], unit: u32) -> (Vec<SymbolGraphic>, Vec<LibPin>) {
    let mut graphics = Vec::new();
    let mut pins = Vec::new();
    fn find_all<'a>(node: &'a [Sexpr], tag: &'a str) -> impl Iterator<Item = &'a [Sexpr]> {
        // the bare keyword `private`, not a text that says "private" (a quoted atom keeps its mark, `Sexpr::Atom`)
        sexpr::find_all(node, tag).filter(|n| !matches!(n.get(1), Some(Sexpr::Atom(a)) if a == "private"))
    }
    {
        for r in find_all(sub, "rectangle") {
            if let (Some(s), Some(e)) = (sexpr::find(r, "start"), sexpr::find(r, "end")) {
                if let (Some(sx), Some(sy), Some(ex), Some(ey)) = (sexpr::num(s, 1), sexpr::num(s, 2), sexpr::num(e, 1), sexpr::num(e, 2)) {
                    graphics.push(SymbolGraphic::Rectangle { unit, start: SPoint::new(sx, sy), end: SPoint::new(ex, ey), stroke_mm: stroke_width(r), filled: is_filled(r) });
                }
            }
        }
        for p in find_all(sub, "polyline") {
            if let Some(pts_node) = sexpr::find(p, "pts") {
                let pts: Vec<SPoint> = sexpr::find_all(pts_node, "xy").filter_map(|xy| Some(SPoint::new(sexpr::num(xy, 1)?, sexpr::num(xy, 2)?))).collect();
                if pts.len() >= 2 {
                    graphics.push(SymbolGraphic::Polyline { unit, pts, stroke_mm: stroke_width(p), filled: is_filled(p) });
                }
            }
        }
        for c in find_all(sub, "circle") {
            if let (Some(center), Some(radius)) = (sexpr::find(c, "center"), sexpr::find(c, "radius").and_then(|r| sexpr::num(r, 1))) {
                if let (Some(cx), Some(cy)) = (sexpr::num(center, 1), sexpr::num(center, 2)) {
                    graphics.push(SymbolGraphic::Circle { unit, center: SPoint::new(cx, cy), radius_mm: radius, stroke_mm: stroke_width(c), filled: is_filled(c) });
                }
            }
        }
        for a in find_all(sub, "arc") {
            if let (Some(s), Some(m), Some(e)) = (sexpr::find(a, "start"), sexpr::find(a, "mid"), sexpr::find(a, "end")) {
                if let (Some(sx), Some(sy), Some(mx), Some(my), Some(ex), Some(ey)) = (sexpr::num(s, 1), sexpr::num(s, 2), sexpr::num(m, 1), sexpr::num(m, 2), sexpr::num(e, 1), sexpr::num(e, 2)) {
                    graphics.push(SymbolGraphic::Arc { unit, start: SPoint::new(sx, sy), mid: SPoint::new(mx, my), end: SPoint::new(ex, ey), stroke_mm: stroke_width(a), filled: is_filled(a) });
                }
            }
        }
        for t in find_all(sub, "text") {
            if let (Some(content), Some(at)) = (sexpr::txt(t, 1), sexpr::find(t, "at")) {
                if let (Some(x), Some(y)) = (sexpr::num(at, 1), sexpr::num(at, 2)) {
                    let angle = sexpr::num(at, 3).unwrap_or(0.0);
                    let size = sexpr::find(t, "effects").and_then(|e| sexpr::find(e, "font")).and_then(|f| sexpr::find(f, "size")).and_then(|s| sexpr::num(s, 1)).unwrap_or(1.27);
                    graphics.push(SymbolGraphic::Text { unit, text: content.to_string(), at: SPoint::new(x, y), angle_deg: angle, size_mm: size });
                }
            }
        }
        // a text box's border and fill (`SCH_IO_KICAD_SEXPR_PARSER::parseSymbolTextBox`), as the engine draws it ([`eda_model::ir::LibrarySymbolGraphic::to_engine_graphics`]);
        // the box itself, its text with it, is in the symbol's `connectivity.text_boxes` ([`connectivity_of`])
        for t in find_all(sub, "text_box") {
            if let Some(tb) = crate::symbol_import::text_box(t, unit, 1) {
                graphics.extend(tb.to_engine_graphics());
            }
        }
        for p in sexpr::find_all(sub, "pin") {
            if let Some(lib_pin) = parse_pin(p, unit) {
                pins.push(lib_pin);
            }
        }
    }
    (graphics, pins)
}

/// `"R_0_1"` -> unit 0, body style 1; `"R_1_2"` -> unit 1, body style 2; a name with no trailing
/// `_<unit>_<style>` pair (should not happen in a real library, but this
/// reader is tolerant, not a validator) defaults to unit 1, body style 1.
pub(crate) fn unit_and_style_of_subname(sub_name: &str) -> (u32, u32) {
    let mut parts = sub_name.rsplitn(3, '_');
    let style = parts.next().and_then(|s| s.parse().ok());
    let unit = parts.next().and_then(|u| u.parse().ok());
    match (unit, style) {
        (Some(u), Some(s)) => (u, s),
        _ => (1, 1),
    }
}

fn stroke_width(item: &[Sexpr]) -> f64 {
    sexpr::find(item, "stroke").and_then(|s| sexpr::find(s, "width")).and_then(|w| sexpr::num(w, 1)).unwrap_or(0.254)
}

fn is_filled(item: &[Sexpr]) -> bool {
    sexpr::find(item, "fill").and_then(|f| sexpr::find(f, "type")).and_then(|t| sexpr::txt(t, 1)).map(|t| t != "none").unwrap_or(false)
}

/// `(pin <etype> <shape> (at x y angle) (length L) (name "N" ...) (number "N" ...))`, of `unit`: the sub-block's own, 0 for a pin of `Name_0_<style>`, which is
/// common to every unit (`LIB_SYMBOL::GetGraphicalPins`), as `SCH_IO_KICAD_SEXPR_PARSER::parseSymbol` gives it. `(hide yes)`, or the bare `hide` of a 2020 file,
/// makes it invisible (`parseSymbolPin`, `T_hide`).
fn parse_pin(item: &[Sexpr], unit: u32) -> Option<LibPin> {
    let electrical_type = sexpr::txt(item, 1)?.to_string();
    let shape = sexpr::txt(item, 2).unwrap_or("line").to_string();
    let at = sexpr::find(item, "at")?;
    let x = sexpr::num(at, 1)?;
    let y = sexpr::num(at, 2)?;
    let angle_deg = sexpr::num(at, 3).unwrap_or(0.0);
    let length_mm = sexpr::find(item, "length").and_then(|l| sexpr::num(l, 1)).unwrap_or(0.0);
    // a `~` of a file older than 20250318 was made the empty text before (`tilde_text::normalize`); a later one is the text `~`
    let name = sexpr::find(item, "name").and_then(|n| sexpr::txt(n, 1)).unwrap_or("").to_string();
    let number = sexpr::find(item, "number").and_then(|n| sexpr::txt(n, 1)).unwrap_or("").to_string();
    Some(LibPin { number, name, electrical_type, shape, at: SPoint::new(x, y), angle_deg, length_mm, unit, hidden: crate::symbol_import::hidden(item) })
}

/// For every part in `model` whose resolved `lib_id`
/// (`eda_model::resolve_lib_id`) is not synthetic and not already in
/// `model.symbols`, try to load it from `lib_root`'s real installed
/// libraries and add it there -- so `model.symbol_of` (explicit list, then
/// [`eda_model::symbol::builtin`]) resolves it with real graphics and real
/// per-pin electrical types. Best-effort, exactly like
/// `resolve_library_footprints`: a lib_id that is not `"Library:Name"`
/// shaped, or whose file/symbol does not exist, is left for `symbol_of`'s
/// built-in fallback to handle, silently -- that is the expected path for
/// most parts (a plain resistor, a generic IC), not an error. Returns one
/// human-readable warning per symbol that resolved to a file that exists
/// but failed to parse.
/// The fields named `Sim.*` of the library symbol `symbol_name` in the `.kicad_sym` (or folder library) at `path` (following `extends` to its parents, the
/// nearest field of a name winning, as `LIB_SYMBOL::Flatten` lays a derived symbol's fields over its parent's), in the order the file has them. Cached per
/// file and modification time, like the library table.
pub fn sim_fields_of(path: &Path, symbol_name: &str) -> Vec<(String, String)> {
    type SimTable = HashMap<String, Vec<(String, String)>>;
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, (Option<std::time::SystemTime>, std::sync::Arc<SimTable>)>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let stamp = crate::symbol_library_modified(path);
    let cached = cache.lock().ok().and_then(|g| g.get(path).filter(|(s, _)| *s == stamp).map(|(_, t)| t.clone()));
    let table = match cached {
        Some(t) => t,
        None => {
            let Ok(text) = crate::read_symbol_library_text(path) else { return Vec::new() };
            let Ok(tree) = sexpr::parse(&text) else { return Vec::new() };
            let Some(root) = tree.as_list() else { return Vec::new() };
            let mut own: HashMap<String, (Option<String>, Vec<(String, String)>)> = HashMap::new();
            for item in sexpr::find_all(root, "symbol") {
                let Some(name) = sexpr::txt(item, 1) else { continue };
                let parent = sexpr::find(item, "extends").and_then(|e| sexpr::txt(e, 1)).map(str::to_string);
                let fields = sexpr::find_all(item, "property")
                    .filter_map(|p| Some((sexpr::txt(p, 1)?.to_string(), sexpr::txt(p, 2).unwrap_or("").to_string())))
                    .filter(|(k, _)| k.starts_with("Sim."))
                    .collect();
                own.insert(name.to_string(), (parent, fields));
            }
            let mut table: SimTable = HashMap::new();
            for name in own.keys() {
                let mut fields: Vec<(String, String)> = Vec::new();
                let mut cur = Some(name.clone());
                let mut depth = 0;
                while let Some(n) = cur.take() {
                    let Some((parent, f)) = own.get(&n) else { break };
                    for (k, v) in f {
                        if !fields.iter().any(|(have, _)| have == k) {
                            fields.push((k.clone(), v.clone()));
                        }
                    }
                    depth += 1;
                    if depth < 32 {
                        cur = parent.clone();
                    }
                }
                table.insert(name.clone(), fields);
            }
            let table = std::sync::Arc::new(table);
            if let Ok(mut g) = cache.lock() {
                g.insert(path.to_path_buf(), (stamp, table.clone()));
            }
            table
        }
    };
    table.get(symbol_name).cloned().unwrap_or_default()
}

pub fn resolve_library_symbols(model: &mut ConstraintModel, lib_root: &Path) -> Vec<String> {
    resolve_library_symbols_with(model, |lib_name| find_symbol_library_file(lib_root, lib_name))
}

/// [`resolve_library_symbols`] with the way a library's nickname finds its `.kicad_sym` file (or folder library) left to the caller -- the libraries of the board's library
/// tables, where a nickname and a file name are two things. `find` is asked only for libraries the model needs.
pub fn resolve_library_symbols_with(model: &mut ConstraintModel, mut find: impl FnMut(&str) -> Option<PathBuf>) -> Vec<String> {
    let have: std::collections::BTreeSet<String> = model.symbols.iter().map(|s| s.lib_id.clone()).collect();
    let mut wanted: Vec<String> = model.parts.iter().map(resolve_lib_id).filter(|id| !eda_model::is_synthetic_lib_id(id) && !have.contains(id)).collect();
    wanted.sort();
    wanted.dedup();

    let mut warnings = Vec::new();
    // The simulation fields of every library symbol a part is drawn with, resolved before or now.
    let mut sim_ids: Vec<String> = model.parts.iter().map(resolve_lib_id).filter(|id| !eda_model::is_synthetic_lib_id(id) && !model.symbol_sim_fields.contains_key(id)).collect();
    sim_ids.sort();
    sim_ids.dedup();
    for lib_id in sim_ids {
        let Some((lib_name, symbol_name)) = lib_id.split_once(':') else { continue };
        let Some(path) = find(lib_name) else { continue };
        let fields = sim_fields_of(&path, symbol_name);
        if !fields.is_empty() {
            model.symbol_sim_fields.insert(lib_id, fields);
        }
    }
    for lib_id in wanted {
        let Some((lib_name, _)) = lib_id.split_once(':') else { continue };
        let Some(path) = find(lib_name) else { continue };
        match load_library_table(&path) {
            Ok(table) => {
                if let Some((_, symbol_name)) = lib_id.split_once(':') {
                    if let Some(sym) = table.get(symbol_name) {
                        let mut sym = sym.clone();
                        sym.lib_id = lib_id.clone();
                        model.symbols.push(sym);
                        // and the symbol whole, as the schematic's cache embeds it (`ConstraintModel::library_symbols`)
                        if let Some(whole) = library_symbol_of(&path, symbol_name, &lib_id) {
                            model.library_symbols.insert(lib_id, whole);
                        }
                    }
                    // A file that parses but does not contain this exact
                    // symbol name is not a warning: `symbol_of` falls back
                    // to `builtin`/synthetic, same as a missing file.
                }
            }
            Err(e) => warnings.push(e),
        }
    }
    warnings
}

/// Derive a standalone `.kicad_sym` library file from a project
/// symbol-library entry (Symbol Editor's "Export .kicad_sym") -- the
/// write-side counterpart of `parse_symbol_library` above, reusing this
/// crate's own format helpers (`crate::sexpr_str`/`crate::fmt_mm_f`) so
/// the two never drift on what a string/number looks like on disk.
///
/// Takes the editable `eda_model::ir::LibrarySymbol` directly (not the
/// resolved, read-only `eda_model::LibSymbol` `to_engine_symbol` produces)
/// because only the editable type still has `pin_numbers_hidden`/
/// `pin_names_hidden`/`pin_name_offset_mm`/`footprint_filters` -- fields
/// the resolved type never modeled at all (see `LibrarySymbol`'s own doc)
/// and this export is the one place in the app that writes them to a real
/// file.
///
/// Units/body styles: KiCad's own `"<name>_<unit>_<style>"` sub-block
/// convention has no file-level "unit count" field at all -- a reader
/// (this crate's own, and real KiCad's) infers it from the units the
/// sub-blocks name, so every declared unit (`1..=unit_count`) gets a
/// sub-block, even an empty one, and a unit count set in the Symbol
/// Properties dialog with nothing yet drawn on a unit still round-trips.
/// Otherwise the sub-blocks are `SaveSymbol`'s: one for each unit and body
/// style that has items (`GetUnitDrawItems`, sorted by unit, then style),
/// an item common to every body style in `_<unit>_0` and one common to
/// every unit in `_0_<style>`, as KiCad writes them.
pub fn export_kicad_sym(sym: &eda_model::ir::LibrarySymbol) -> String {
    export_kicad_sym_library(&[sym])
}

/// The whole project symbol library as one `.kicad_sym` (`eeschema.SymbolLibraryControl.saveLibraryAs`, Ctrl+Shift+S):
/// one `(kicad_symbol_lib ...)` holding every symbol, each written exactly as [`export_kicad_sym`] writes a single one.
pub fn export_kicad_sym_library(syms: &[&eda_model::ir::LibrarySymbol]) -> String {
    export_kicad_sym_library_with(syms, &std::collections::BTreeMap::new())
}

/// The `(version ..)` of a library this writer makes: 20251024, KiCad 10's (`SCH_WRITER_V10::SYMBOL_LIB_VERSION`, what KiCad 25ec2335 stamps on a library it saves for
/// KiCad 10, `SaveSymbolLibraryForTarget`, and KiCad 8303b2ad's own `SEXPR_SYMBOL_LIB_FILE_VERSION`). This writer writes KiCad 10's form (no ellipse, no pin maps, no
/// line-ending shapes, a bold text's thickness the drawn width), which 25ec2335's newer versions (20261015) would read otherwise, and a version of 20250827 or later is
/// what makes a reader take `(body_styles ..)` as declared: before it KiCad 8303b2ad told De Morgan from the `_N_2` sub-symbols whatever the form said, so a symbol of
/// three custom styles read as De Morgan (UI-LEFT-2 YY3).
pub const LIBRARY_VERSION: i64 = 20251024;

/// [`export_kicad_sym_library`] for symbols that embed files (`embedded`, by `lib_id`): each symbol's `(embedded_fonts ..)` and `(embedded_files ..)` with the data
/// (`SCH_IO_KICAD_SEXPR_LIB_CACHE::SaveSymbol`, where `aIncludeData` is true for a library).
pub fn export_kicad_sym_library_with(syms: &[&eda_model::ir::LibrarySymbol], embedded: &std::collections::BTreeMap<String, eda_model::embedded_files::EmbeddedFiles>) -> String {
    use std::fmt::Write as _;
    let mut out = library_header();
    for sym in syms {
        write_symbol(&mut out, sym, embedded.get(&sym.lib_id));
    }
    writeln!(out, ")").unwrap();
    out
}

/// The first line of a library this writer makes (`formatLibraryHeader`), with its line break: [`LIBRARY_VERSION`], a version where `~` is a text of its own (from
/// 20250318; an empty text is `""`) and where the body styles are the declared ones (from 20250827, `parseLibSymbol`).
pub(crate) fn library_header() -> String {
    format!("(kicad_symbol_lib (version {LIBRARY_VERSION}) (generator \"eda\") (generator_version \"1.0\")\n")
}

fn write_symbol(out: &mut String, sym: &eda_model::ir::LibrarySymbol, embedded: Option<&eda_model::embedded_files::EmbeddedFiles>) {
    let bare_name = sym.lib_id.rsplit(':').next().unwrap_or(sym.lib_id.as_str());
    write_symbol_named_with(out, sym, bare_name, embedded);
}

/// One symbol block as [`export_kicad_sym`] writes it, under the name `outer_name`: the bare name in a library file, the full
/// `Library:Name` in a schematic's `(lib_symbols ...)` cache (`SCH_IO_KICAD_SEXPR_LIB_CACHE::SaveSymbol( aSymbol, aFormatter, aName )`),
/// whose `<bare>_<unit>_<style>` sub-blocks keep the bare name.
pub(crate) fn write_symbol_named(out: &mut String, sym: &eda_model::ir::LibrarySymbol, outer_name: &str) {
    write_symbol_named_with(out, sym, outer_name, None);
}

/// [`write_symbol_named`] with the files the symbol embeds, written at the end of its block as KiCad's `SaveSymbol` does.
pub(crate) fn write_symbol_named_with(out: &mut String, sym: &eda_model::ir::LibrarySymbol, outer_name: &str, embedded: Option<&eda_model::embedded_files::EmbeddedFiles>) {
    use std::fmt::Write as _;

    // a text read before its looks were members of the text has them in the kept style: written from the text, as an edit would have them
    let absorbed;
    let sym = if sym.kicad.text_styles.is_empty() {
        sym
    } else {
        absorbed = {
            let mut s = sym.clone();
            s.absorb_kept_text_styles();
            s
        };
        &absorbed
    };

    // the sub-blocks are named for the block they are in: `<bare>_<unit>_<style>` of `outer_name` (a symbol's own copy in the cache, `GATE_1`, has `GATE_1_1_1`: KiCad refuses
    // a sub-block whose name does not start with its parent's)
    let block_name = outer_name.rsplit(':').next().unwrap_or(outer_name);
    let yn = |b: bool| if b { "yes" } else { "no" };
    let max_style: u32 = sym.body_style_count();

    // `SCH_IO_KICAD_SEXPR_LIB_CACHE::SaveSymbol` of a derived symbol: `(symbol "Name" (extends "Parent")`, its fields and the keywords and footprint filters it has -- no drawing,
    // no unit or pin options (they are its root's).
    if let Some(parent) = &sym.extends {
        writeln!(out, "\t(symbol {} (extends {})", crate::sexpr_str(outer_name), crate::sexpr_str(eda_model::sym_fields::bare_name(parent))).unwrap();
        write_fields(out, sym);
        if let Some(list) = embedded {
            crate::embedded::write_owner(out, list, 2, false);
        }
        writeln!(out, "\t)").unwrap();
        return;
    }

    writeln!(out, "\t(symbol {}", crate::sexpr_str(outer_name)).unwrap();
    // `(power global)` / `(power local)` (`IsGlobalPower`, `IsLocalPower`)
    if sym.power {
        writeln!(out, "\t\t(power {})", if sym.power_local { "local" } else { "global" }).unwrap();
    }
    // `(body_styles demorgan)` / `(body_styles "Name" ..)` of a symbol of several body styles (`IsMultiBodyStyle`, `HasDeMorganBodyStyles`, `GetBodyStyleNames`), which
    // a reader of this file's version (20251024) takes as declared: KiCad 8303b2ad and 25ec2335 both keep the custom names and their number.
    if sym.is_multi_body_style() {
        if sym.has_alternate_body_style {
            writeln!(out, "\t\t(body_styles demorgan)").unwrap();
        } else {
            writeln!(out, "\t\t(body_styles {})", sym.body_style_names.iter().map(|n| crate::sexpr_str(n)).collect::<Vec<_>>().join(" ")).unwrap();
        }
    }
    writeln!(out, "\t\t(pin_numbers (hide {}))", yn(sym.pin_numbers_hidden)).unwrap();
    writeln!(out, "\t\t(pin_names (offset {}) (hide {}))", crate::fmt_mm_f(sym.pin_name_offset_mm), yn(sym.pin_names_hidden)).unwrap();
    writeln!(out, "\t\t(exclude_from_sim {}) (in_bom {}) (on_board {}) (in_pos_files {})", yn(sym.exclude_from_sim), yn(sym.in_bom), yn(sym.on_board), yn(!sym.exclude_from_pos_files)).unwrap();
    writeln!(out, "\t\t(duplicate_pin_numbers_are_jumpers {})", yn(sym.kicad.duplicate_pin_numbers_are_jumpers)).unwrap();
    if !sym.kicad.jumper_pin_groups.is_empty() {
        write!(out, "\t\t(jumper_pin_groups").unwrap();
        for g in &sym.kicad.jumper_pin_groups {
            write!(out, " ({})", g.iter().map(|n| crate::sexpr_str(n)).collect::<Vec<_>>().join(" ")).unwrap();
        }
        writeln!(out, ")").unwrap();
    }
    write_fields(out, sym);

    // `GetUnitDrawItems`, sorted by unit and then body style: one sub-symbol for each (unit, body style) that has items -- body style 0 is an item common to every
    // body style (`Name_<unit>_0`), unit 0 one common to every unit. A unit up to the unit count that draws nothing still gets its (empty) sub-symbol, so that the count
    // reads back.
    let mut blocks: std::collections::BTreeSet<(u32, u32)> = std::collections::BTreeSet::new();
    // (an item of the alternate body style of a symbol that has none is not written, as it never was)
    blocks.extend(sym.graphics.iter().filter(|g| g.body_style() <= max_style).map(|g| (g.unit(), g.body_style())));
    blocks.extend(sym.pins.iter().filter(|p| p.body_style <= max_style).map(|p| (p.unit, p.body_style)));
    blocks.extend(sym.kicad.items.iter().filter(|k| k.body_style <= max_style).map(|k| (k.unit, k.body_style)));
    for unit in 1..=sym.unit_count.max(1) {
        if !blocks.iter().any(|(u, _)| *u == unit) {
            blocks.insert((unit, 1));
        }
    }
    for (unit, style) in blocks {
        writeln!(out, "\t\t(symbol \"{block_name}_{unit}_{style}\"").unwrap();
        if let Some(name) = sym.kicad.unit_names.get(&unit) {
            writeln!(out, "\t\t\t(unit_name {})", crate::sexpr_str(name)).unwrap();
        }
        for g in sym.graphics.iter().filter(|g| g.unit() == unit && g.body_style() == style) {
            write_symbol_graphic_with(out, g, sym.kicad.stroke_types.get(g.id()).map(String::as_str), sym.kicad.text_styles.get(g.id()), sym.kicad.graphic_looks.get(g.id()));
        }
        for k in sym.kicad.items.iter().filter(|k| k.unit == unit && k.body_style == style) {
            writeln!(out, "\t\t\t{}", k.text).unwrap();
        }
        for p in sym.pins.iter().filter(|p| p.unit == unit && p.body_style == style) {
            write_symbol_pin(out, p);
        }
        writeln!(out, "\t\t)").unwrap();
    }

    if let Some(list) = embedded {
        crate::embedded::write_owner(out, list, 2, false);
    }
    writeln!(out, "\t)").unwrap();
}

/// The symbol's `(property ...)` forms (`saveField` for each field in order, then `saveDcmInfoAsFields`: the keywords and the footprint filters, hidden, only when there are some).
fn write_fields(out: &mut String, sym: &eda_model::ir::LibrarySymbol) {
    for f in sym.all_fields() {
        write_field_with(out, &f, sym.kicad.field_looks.get(&f.name));
    }
    // "a custom lock property is used to preserve the locked flag state": a root symbol's, after its fields
    if sym.units_locked && sym.extends.is_none() {
        write_field(out, &eda_model::sym_fields::LibrarySymbolField::named("ki_locked", ""));
    }
    if !sym.keywords.is_empty() {
        write_field(out, &hidden_field("ki_keywords", &sym.keywords));
    }
    if !sym.footprint_filters.is_empty() {
        write_field(out, &hidden_field("ki_fp_filters", &sym.footprint_filters.join(" ")));
    }
}

fn hidden_field(name: &str, text: &str) -> eda_model::sym_fields::LibrarySymbolField {
    eda_model::sym_fields::LibrarySymbolField { hidden: true, ..eda_model::sym_fields::LibrarySymbolField::named(name, text) }
}

/// `saveField`: `(property "Name" "text" (at x y angle) (show_name yes) (do_not_autoplace yes) (effects (font (size h h) bold italic) (justify left top) (hide yes)))` -- the
/// `show_name` and `do_not_autoplace` forms only when they are on, and `hide` inside `effects` (`(effects (font ...) (hide yes))`, as the schematic writer has it: a bare `hide`
/// after the closing parenthesis is no KiCad syntax, and kicad-cli answers "Unable to load library" to a file that has one).
fn write_field(out: &mut String, f: &eda_model::sym_fields::LibrarySymbolField) {
    write_field_with(out, f, None);
}

/// [`write_field`] with the field's face and colour (`EDA_TEXT::Format`: `(face ..)` first in `(font ..)`, `(color ..)` last; UI-LEFT-2 YY2).
fn write_field_with(out: &mut String, f: &eda_model::sym_fields::LibrarySymbolField, looks: Option<&eda_model::lib_keep::KeptFieldLooks>) {
    use eda_model::sym_fields::{FieldHAlign, FieldVAlign};
    use std::fmt::Write as _;
    let mut font = format!("(font {}(size {} {})", face_of(looks.and_then(|l| l.font.as_deref())), crate::fmt_mm_f(f.size_mm), crate::fmt_mm_f(f.size_mm));
    if let Some(t) = looks.and_then(|l| l.thickness_mm) {
        font.push_str(&format!(" (thickness {})", crate::fmt_mm_f(t)));
    }
    if f.bold {
        font.push_str(" bold");
    }
    if f.italic {
        font.push_str(" italic");
    }
    font.push_str(&color_of(looks.and_then(|l| l.color)));
    font.push(')');
    let mut justify: Vec<&str> = Vec::new();
    match f.h_align {
        FieldHAlign::Left => justify.push("left"),
        FieldHAlign::Right => justify.push("right"),
        FieldHAlign::Center => {}
    }
    match f.v_align {
        FieldVAlign::Top => justify.push("top"),
        FieldVAlign::Bottom => justify.push("bottom"),
        FieldVAlign::Center => {}
    }
    let justify = if justify.is_empty() { String::new() } else { format!(" (justify {})", justify.join(" ")) };
    let hide = if f.hidden { " (hide yes)" } else { "" };
    let show_name = if f.show_name { " (show_name yes)" } else { "" };
    let do_not_autoplace = if f.do_not_autoplace { " (do_not_autoplace yes)" } else { "" };
    writeln!(
        out,
        "\t\t(property {}{} {} (at {} {} {}){show_name}{do_not_autoplace} (effects {font}{justify}{hide}))",
        if f.private { "private " } else { "" },
        crate::sexpr_str(&f.name),
        crate::sexpr_str(&f.text),
        crate::fmt_mm_f(f.at.x),
        crate::fmt_mm_f(f.at.y),
        crate::fmt_mm_f(f.angle_deg)
    )
    .unwrap();
}

pub(crate) fn write_symbol_graphic(out: &mut String, g: &eda_model::ir::LibrarySymbolGraphic, stroke_type: Option<&str>, text_style: Option<&eda_model::lib_keep::KeptTextStyle>) {
    write_symbol_graphic_with(out, g, stroke_type, text_style, None);
}

/// [`write_symbol_graphic`] with what the graphic keeps beside it (UI-LEFT-2 YY2): a shape's `private` (`formatRect` .. `formatPoly`'s `aIsPrivate`), its stroke's
/// colour (`STROKE_PARAMS::Format`), its fill's colour and hatch (`formatFill`), a rectangle's `(radius ..)` (`formatRect`, when above 0); a text's `(href ..)`
/// (`EDA_TEXT::Format`).
pub(crate) fn write_symbol_graphic_with(out: &mut String, g: &eda_model::ir::LibrarySymbolGraphic, stroke_type: Option<&str>, text_style: Option<&eda_model::lib_keep::KeptTextStyle>, looks: Option<&eda_model::lib_keep::KeptGraphicLooks>) {
    use eda_model::ir::{LibraryFill, LibrarySymbolGraphic as G};
    use std::fmt::Write as _;
    let looks = looks.cloned().unwrap_or_default();
    // `formatFill`: a colour fill, or a hatched one (the shape's `Color` with its hatch kept beside it), with its colour (`COLOR4D::UNSPECIFIED` as `0 0 0 0`)
    let fill_tok = |f: LibraryFill| match f {
        LibraryFill::None => "none",
        LibraryFill::Outline => "outline",
        LibraryFill::Background => "background",
        LibraryFill::Color => looks.hatch.as_deref().unwrap_or("color"),
    };
    let kind = stroke_type.unwrap_or("default");
    let stroke_color = color_of(looks.stroke_color);
    let stroke = |s: f64| format!("(stroke (width {}) (type {kind}){stroke_color})", crate::fmt_mm_f(s));
    let fill = |f: LibraryFill| {
        if f == LibraryFill::Color {
            format!("(fill (type {}) (color {}))", fill_tok(f), crate::sch_extras_io::color_str(looks.fill_color.unwrap_or(eda_model::sch_extras::SchColor { r: 0, g: 0, b: 0, a: 0 })))
        } else {
            format!("(fill (type {}))", fill_tok(f))
        }
    };
    let pt = |p: eda_model::symbol::SPoint| format!("{} {}", crate::fmt_mm_f(p.x), crate::fmt_mm_f(p.y));
    let shape_private = if looks.private { "private " } else { "" };
    let href = if looks.hyperlink.is_empty() { String::new() } else { format!(" (href {})", crate::sexpr_str(&looks.hyperlink)) };
    match g {
        G::Rectangle { start, end, stroke_mm, fill: f, .. } => {
            let radius = if looks.radius_mm > 0.0 { format!(" (radius {})", crate::fmt_mm_f(looks.radius_mm)) } else { String::new() };
            writeln!(out, "\t\t\t(rectangle {shape_private}(start {}) (end {}){radius} {} {})", pt(*start), pt(*end), stroke(*stroke_mm), fill(*f)).unwrap();
        }
        G::Polyline { pts, stroke_mm, fill: f, .. } => {
            write!(out, "\t\t\t(polyline {shape_private}(pts").unwrap();
            for p in pts {
                write!(out, " (xy {})", pt(*p)).unwrap();
            }
            writeln!(out, ") {} {})", stroke(*stroke_mm), fill(*f)).unwrap();
        }
        G::Circle { center, radius_mm, stroke_mm, fill: f, .. } => {
            writeln!(out, "\t\t\t(circle {shape_private}(center {}) (radius {}) {} {})", pt(*center), crate::fmt_mm_f(*radius_mm), stroke(*stroke_mm), fill(*f)).unwrap();
        }
        G::Arc { start, mid, end, stroke_mm, fill: f, .. } => {
            writeln!(out, "\t\t\t(arc {shape_private}(start {}) (mid {}) (end {}) {} {})", pt(*start), pt(*mid), pt(*end), stroke(*stroke_mm), fill(*f)).unwrap();
        }
        G::Text { text, at, angle_deg, size_mm, bold, italic, h_align, v_align, private, font: face, text_color, .. } => {
            use eda_model::sym_fields::{FieldHAlign, FieldVAlign};
            // `EDA_TEXT::Format`: the face, the size, the pen the file gave, bold and italic, the colour; `(justify ..)` with the horizontal word, then the vertical one
            // (each left out when centred), then what else the file said there; hidden
            let style = text_style.cloned().unwrap_or_default();
            let mut font = face_of(face.as_deref());
            font.push_str(&format!("(size {} {})", crate::fmt_mm_f(*size_mm), crate::fmt_mm_f(*size_mm)));
            if let Some(t) = style.thickness_mm {
                font.push_str(&format!(" (thickness {})", crate::fmt_mm_f(t)));
            }
            if *bold || style.bold {
                font.push_str(" bold");
            }
            if *italic || style.italic {
                font.push_str(" italic");
            }
            font.push_str(&color_of(*text_color));
            let mut words: Vec<&str> = Vec::new();
            match h_align {
                FieldHAlign::Left => words.push("left"),
                FieldHAlign::Right => words.push("right"),
                FieldHAlign::Center => {}
            }
            match v_align {
                FieldVAlign::Top => words.push("top"),
                FieldVAlign::Bottom => words.push("bottom"),
                FieldVAlign::Center => {}
            }
            words.extend(style.justify.iter().map(String::as_str).filter(|w| !matches!(*w, "left" | "right" | "top" | "bottom")));
            let justify = if words.is_empty() { String::new() } else { format!(" (justify {})", words.join(" ")) };
            let hide = if style.hidden { " (hide yes)" } else { "" };
            // `saveText`: `(text private "..")` for a text private to the Symbol Editor
            let private = if *private { "private " } else { "" };
            writeln!(out, "\t\t\t(text {private}{} (at {} {} {}) (effects (font {font}){justify}{href}{hide}))", crate::sexpr_str(text), crate::fmt_mm_f(at.x), crate::fmt_mm_f(at.y), crate::fmt_mm_f(*angle_deg)).unwrap();
        }
        // `formatBezier`: the four points (start, the two control points, end), the stroke and the fill
        G::Bezier { start, c1, c2, end, stroke_mm, fill: f, .. } => {
            writeln!(out, "\t\t\t(bezier {shape_private}(pts (xy {}) (xy {}) (xy {}) (xy {})) {} {})", pt(*start), pt(*c1), pt(*c2), pt(*end), stroke(*stroke_mm), fill(*f)).unwrap();
        }
        // `SCH_IO_KICAD_SEXPR_LIB_CACHE::saveTextBox`: the box is its start, its angle and the size from the start to the opposite corner (both in the symbol's Y-up mm), the four margins, the
        // stroke and the fill, and `EDA_TEXT::Format`'s effects. A border of no width is the width -1 of a schematic's units, 0.0001 mm (`STROKE_PARAMS`); the file's default
        // alignment is centre, so a text box written left and top says so.
        G::TextBox { text, start, end, angle_deg, size_mm, bold, italic, h_align, v_align, margin_mm, stroke_mm, fill: f, private, font: face, text_color, stroke_color, fill_color, .. } => {
            use eda_model::sym_fields::{FieldHAlign, FieldVAlign};
            let margin = crate::fmt_mm_f(eda_model::ir::text_box_margin_mm(*size_mm, *margin_mm));
            let width = if *stroke_mm < 0.0 { "-0.0001".to_string() } else { crate::fmt_mm_f(*stroke_mm) };
            let mut justify: Vec<&str> = Vec::new();
            match h_align {
                FieldHAlign::Left => justify.push("left"),
                FieldHAlign::Right => justify.push("right"),
                FieldHAlign::Center => {}
            }
            match v_align {
                FieldVAlign::Top => justify.push("top"),
                FieldVAlign::Bottom => justify.push("bottom"),
                FieldVAlign::Center => {}
            }
            let justify = if justify.is_empty() { String::new() } else { format!(" (justify {})", justify.join(" ")) };
            let size = crate::fmt_mm_f(*size_mm);
            // `saveTextBox`: `private` before the text; `STROKE_PARAMS::Format`'s `(color ..)` when the border has one; `formatFill`'s `(color ..)` of a colour fill
            // (`COLOR4D::UNSPECIFIED` as `0 0 0 0`); `EDA_TEXT::Format`'s face first in `(font ..)` and the colour last
            let private = if *private { "private " } else { "" };
            let stroke_color = color_of(*stroke_color);
            let fill = if *f == LibraryFill::Color { format!("(fill (type {}) (color {}))", fill_tok(*f), crate::sch_extras_io::color_str(fill_color.unwrap_or(eda_model::sch_extras::SchColor { r: 0, g: 0, b: 0, a: 0 }))) } else { fill(*f) };
            let face = face_of(face.as_deref());
            let font_color = color_of(*text_color);
            let pen = text_style.and_then(|t| t.thickness_mm).map(|t| format!(" (thickness {})", crate::fmt_mm_f(t))).unwrap_or_default();
            writeln!(
                out,
                "\t\t\t(text_box {private}{} (at {} {} {}) (size {} {}) (margins {margin} {margin} {margin} {margin}) (stroke (width {width}) (type {kind}){stroke_color}) {fill} (effects (font {face}(size {size} {size}){pen}{}{}{font_color}){justify}{href}))",
                crate::sexpr_str(text),
                crate::fmt_mm_f(start.x),
                crate::fmt_mm_f(start.y),
                crate::fmt_mm_f(*angle_deg),
                crate::fmt_mm_f(end.x - start.x),
                crate::fmt_mm_f(end.y - start.y),
                if *bold { " bold" } else { "" },
                if *italic { " italic" } else { "" },
            )
            .unwrap();
        }
    }
}

/// `EDA_TEXT::Format`'s `(face "..")`, first in `(font ..)`, when the text has a font of its own; with its trailing space.
fn face_of(face: Option<&str>) -> String {
    face.map(|n| format!("(face {}) ", crate::sexpr_str(n))).unwrap_or_default()
}

/// ` (color r g b a)` of a colour that is not `COLOR4D::UNSPECIFIED` (`STROKE_PARAMS::Format`, `EDA_TEXT::Format`), with its leading space.
fn color_of(c: Option<eda_model::sch_extras::SchColor>) -> String {
    c.filter(|c| !(c.r == 0 && c.g == 0 && c.b == 0 && c.a == 0)).map(|c| format!(" (color {})", crate::sch_extras_io::color_str(c))).unwrap_or_default()
}

fn write_symbol_pin(out: &mut String, p: &eda_model::ir::LibrarySymbolPin) {
    use std::fmt::Write as _;
    let name_size = p.name_size_mm.unwrap_or(1.27);
    let number_size = p.number_size_mm.unwrap_or(1.27);
    write!(out, "\t\t\t(pin {} {} (at {} {} {}) (length {})", p.electrical_type, p.shape, crate::fmt_mm_f(p.at.x), crate::fmt_mm_f(p.at.y), crate::fmt_mm_f(p.angle_deg), crate::fmt_mm_f(p.length_mm)).unwrap();
    if p.hidden {
        write!(out, " hide").unwrap();
    }
    write!(
        out,
        " (name {} (effects (font (size {} {})))) (number {} (effects (font (size {} {}))))",
        // an empty name is `""` (a `~` would be read as one in a file before 20250318, and as the text `~` in one after)
        crate::sexpr_str(&p.name),
        crate::fmt_mm_f(name_size),
        crate::fmt_mm_f(name_size),
        crate::sexpr_str(&p.number),
        crate::fmt_mm_f(number_size),
        crate::fmt_mm_f(number_size),
    )
    .unwrap();
    // `SCH_IO_KICAD_SEXPR_LIB_CACHE::savePin`: the alternates in the map's order (by name), "any invalid alternates" -- one with no name -- left out
    let mut alts: Vec<&eda_model::ir::PinAlternate> = p.alternates.iter().filter(|a| !a.name.is_empty()).collect();
    alts.sort_by(|a, b| a.name.cmp(&b.name));
    for a in alts {
        write!(out, " (alternate {} {} {})", crate::sexpr_str(&a.name), a.electrical_type, a.shape).unwrap();
    }
    writeln!(out, ")").unwrap();
}

#[cfg(test)]
mod tests {
    use super::*;

    const MINI_LIB: &str = r##"(kicad_symbol_lib (version 20231120) (generator "kicad_symbol_editor")
        (symbol "R"
            (pin_numbers (hide yes))
            (pin_names (offset 0))
            (exclude_from_sim no) (in_bom yes) (on_board yes)
            (property "Reference" "R" (at 2.032 0 90) (effects (font (size 1.27 1.27))))
            (property "Value" "R" (at 0 0 90) (effects (font (size 1.27 1.27))))
            (property "Datasheet" "" (at 0 0 0) (effects (font (size 1.27 1.27))))
            (property "Description" "Resistor" (at 0 0 0) (effects (font (size 1.27 1.27))))
            (symbol "R_0_1"
                (rectangle (start -1.016 -2.54) (end 1.016 2.54) (stroke (width 0.254) (type default)) (fill (type none)))
            )
            (symbol "R_1_1"
                (pin passive line (at 0 3.81 270) (length 1.27) (name "" (effects (font (size 1.27 1.27)))) (number "1" (effects (font (size 1.27 1.27)))))
                (pin passive line (at 0 -3.81 90) (length 1.27) (name "" (effects (font (size 1.27 1.27)))) (number "2" (effects (font (size 1.27 1.27)))))
            )
        )
        (symbol "AP1117-15"
            (property "Datasheet" "http://example.com/ap1117.pdf" (at 0 0 0) (effects (font (size 1.27 1.27))))
            (symbol "AP1117-15_0_1"
                (rectangle (start -5.08 -5.08) (end 5.08 1.905) (stroke (width 0.254) (type default)) (fill (type background)))
            )
            (symbol "AP1117-15_1_1"
                (pin power_in line (at 0 -7.62 90) (length 2.54) (name "GND" (effects (font (size 1.27 1.27)))) (number "1" (effects (font (size 1.27 1.27)))))
                (pin power_out line (at 7.62 0 180) (length 2.54) (name "VO" (effects (font (size 1.27 1.27)))) (number "2" (effects (font (size 1.27 1.27)))))
                (pin power_in line (at -7.62 0 0) (length 2.54) (name "VI" (effects (font (size 1.27 1.27)))) (number "3" (effects (font (size 1.27 1.27)))))
            )
        )
        (symbol "AMS1117-3.3"
            (extends "AP1117-15")
            (property "Value" "AMS1117-3.3" (at 0 3.175 0) (effects (font (size 1.27 1.27))))
            (property "Datasheet" "http://example.com/ds1117.pdf" (at 0 0 0) (effects (font (size 1.27 1.27))))
        )
        (symbol "GND"
            (power)
            (pin_names (offset 0) (hide yes))
            (property "Reference" "#PWR" (at 0 -6.35 0) (effects (font (size 1.27 1.27))))
            (property "Value" "GND" (at 0 -3.81 0) (effects (font (size 1.27 1.27))))
            (symbol "GND_0_1"
                (polyline (pts (xy 0 0) (xy 0 -1.27) (xy 1.27 -1.27) (xy 0 -2.54) (xy -1.27 -1.27) (xy 0 -1.27)) (stroke (width 0) (type default)) (fill (type none)))
            )
            (symbol "GND_1_1"
                (pin power_in line (at 0 0 270) (length 0) (name "" (effects (font (size 1.27 1.27)))) (number "1" (effects (font (size 1.27 1.27)))))
            )
        )
    )"##;

    #[test]
    fn parses_plain_symbol_graphics_and_pins() {
        let table = parse_symbol_library(MINI_LIB).unwrap();
        let r = table.get("R").expect("R present");
        assert_eq!(r.pins.len(), 2);
        assert_eq!(r.pins[0].number, "1");
        assert_eq!(r.pins[0].electrical_type, "passive");
        assert!(matches!(r.graphics[0], SymbolGraphic::Rectangle { .. }));
        assert!(!r.power);
    }

    /// A gate with a second ("De Morgan") body: `_1_0` (body style 0) is drawn in both, `_1_1` only in the normal one, `_1_2` only in the alternate one
    /// (`SCH_IO_KICAD_SEXPR_PARSER::parseSymbol`: the second number of the sub-symbol's name is the body style of every item inside it).
    const DEMORGAN_LIB: &str = r##"(kicad_symbol_lib (version 20241209) (generator "test")
        (symbol "NAND" (pin_names (offset 1.016)) (in_bom yes) (on_board yes)
            (property "Reference" "U" (at 0 0 0) (effects (font (size 1.27 1.27))))
            (symbol "NAND_1_0"
                (text "shared" (at 0 5.08 0) (effects (font (size 1.27 1.27))))
            )
            (symbol "NAND_1_1"
                (rectangle (start -2.54 2.54) (end 2.54 -2.54) (stroke (width 0.254) (type default)) (fill (type background)))
                (pin input line (at -7.62 1.27 0) (length 5.08) (name "A" (effects (font (size 1.27 1.27)))) (number "1" (effects (font (size 1.27 1.27)))))
                (pin output line (at 7.62 0 180) (length 5.08) (name "Y" (effects (font (size 1.27 1.27)))) (number "3" (effects (font (size 1.27 1.27)))))
            )
            (symbol "NAND_1_2"
                (polyline (pts (xy -2.54 2.54) (xy 2.54 0) (xy -2.54 -2.54) (xy -2.54 2.54)) (stroke (width 0.254) (type default)) (fill (type none)))
                (pin input inverted (at -7.62 1.27 0) (length 5.08) (name "A" (effects (font (size 1.27 1.27)))) (number "1" (effects (font (size 1.27 1.27)))))
                (pin output line (at 7.62 0 180) (length 5.08) (name "Y" (effects (font (size 1.27 1.27)))) (number "3" (effects (font (size 1.27 1.27)))))
            )
        )
    )"##;

    #[test]
    fn a_symbol_with_a_second_body_style_keeps_each_body_apart() {
        let table = parse_symbol_library(DEMORGAN_LIB).unwrap();
        let nand = table.get("NAND").expect("NAND present");
        // the normal body: the shared text and the rectangle, its two pins -- not the alternate body's items drawn over them
        assert_eq!(nand.graphics.len(), 2);
        assert!(nand.graphics.iter().any(|g| matches!(g, SymbolGraphic::Rectangle { .. })));
        assert!(!nand.graphics.iter().any(|g| matches!(g, SymbolGraphic::Polyline { .. })));
        assert_eq!(nand.pins.len(), 2);
        assert!(nand.pins.iter().all(|p| p.shape == "line"));
        // the alternate one: the shared text and its own outline and pins
        let alt = nand.alternate.as_ref().expect("a sub-symbol of body style 2 makes an alternate body");
        assert_eq!(alt.graphics.len(), 2);
        assert!(alt.graphics.iter().any(|g| matches!(g, SymbolGraphic::Polyline { .. })));
        assert!(!alt.graphics.iter().any(|g| matches!(g, SymbolGraphic::Rectangle { .. })));
        assert_eq!(alt.pins.len(), 2);
        assert!(alt.pins.iter().any(|p| p.number == "1" && p.shape == "inverted"), "the alternate body's pin 1 has the bubble");
        assert_eq!(nand.body_style_count(), 2);
        // a placed symbol in style 2 draws the alternate body, in style 1 (or any other) the normal one
        assert!(nand.in_style(2).graphics.iter().any(|g| matches!(g, SymbolGraphic::Polyline { .. })));
        assert!(nand.in_style(1).graphics.iter().any(|g| matches!(g, SymbolGraphic::Rectangle { .. })));
        // a symbol with one body has no alternate
        assert!(parse_symbol_library(MINI_LIB).unwrap().get("R").unwrap().alternate.is_none());
    }

    /// KiCad 25ec2335's custom body styles (UI-LEFT-2 YY3): a symbol of three declared styles has every body (`GetBodyStyleCount()` 3), a style above the declared
    /// count is pruned (`PruneBodyStyleDrawItems`), and the library this writer makes says 20251024, where KiCad 8303b2ad takes the declaration as it is.
    #[test]
    fn three_custom_body_styles_read_as_three_bodies() {
        let lib = r#"(kicad_symbol_lib (version 20251024) (symbol "G" (body_styles "Front" "Side" "Top")
            (symbol "G_0_0" (rectangle (start -1 -1) (end 1 1) (stroke (width 0) (type default)) (fill (type none))))
            (symbol "G_1_1" (pin input line (at -3 0 0) (length 2) (name "A") (number "1")))
            (symbol "G_1_2" (pin input line (at -3 1 0) (length 2) (name "A") (number "1")))
            (symbol "G_1_3" (pin input line (at -3 2 0) (length 2) (name "A") (number "1")))
            (symbol "G_1_4" (pin input line (at -3 3 0) (length 2) (name "A") (number "1")))))"#;
        let g = parse_symbol_library(lib).unwrap().remove("G").unwrap();
        assert_eq!(g.body_style_count(), 3, "the fourth sub-symbol is past the declared count");
        assert_eq!(g.connectivity.body_style_names, ["Front", "Side", "Top"]);
        for (style, y) in [(1, 0.0), (2, 1.0), (3, 2.0)] {
            let (graphics, pins) = g.body_of(style).unwrap();
            assert_eq!((graphics.len(), pins[0].at.y), (1, y), "style {style}: the shared rectangle and its own pin");
            assert_eq!(g.in_style(style).pins[0].at.y, y);
        }
        assert_eq!(g.body_style_description(3), "Top");
        assert!(library_header().starts_with("(kicad_symbol_lib (version 20251024)"));
        // the design library's symbol back to the engine's: the same three bodies
        let back = eda_model::ir::LibrarySymbol::from_engine_symbol(&g);
        assert_eq!((back.body_style_names.len(), back.has_alternate_body_style), (3, false));
        let again = back.to_engine_symbol();
        assert_eq!((again.body_style_count(), again.in_style(3).pins[0].at.y), (3, 2.0));
    }

    /// The real library, when KiCad is installed: 74xx's gates have a De Morgan body, and the normal one is no longer drawn doubled with it.
    #[test]
    fn the_installed_74xx_library_reads_its_de_morgan_bodies() {
        let root = default_symbol_library_root();
        let Some(path) = find_symbol_library_file(&root, "74xx") else { return };
        let table = load_library_table(&path).unwrap();
        let ls00 = table.get("74LS00").expect("74LS00 present");
        let alt = ls00.alternate.as_ref().expect("a 74LS00 gate has a De Morgan body");
        let (normal_box, alt_box) = (eda_engine_bbox(ls00), eda_engine_bbox(&ls00.in_style(2)));
        assert_eq!(normal_box, alt_box, "the two bodies of a gate have the same pins, so the same box and the symbol does not move when its body style does");
        assert!(!ls00.graphics.is_empty() && !alt.graphics.is_empty(), "each body draws something");
        assert_ne!(ls00.graphics, alt.graphics, "and not the same thing");
        // gate A's three pins in each body
        let pins_of_unit = |pins: &[LibPin], u: u32| pins.iter().filter(|p| p.unit == u).count();
        assert_eq!(pins_of_unit(&ls00.pins, 1), 3);
        assert_eq!(pins_of_unit(&alt.pins, 1), 3);
    }

    /// A pin of a `Name_0_<style>` block is common to every unit (`LIB_SYMBOL::GetGraphicalPins`: "when m_unit == 0, the item is common to all units"), so it stays
    /// unit 0 and `GetUnitPinInfo` lists it in each unit: `Device:D_Dual_CommonAnode_AKK_Split`'s common anode (pin 1) is in A with K1 and in B with K2.
    #[test]
    fn a_common_pin_of_a_multi_unit_symbol_is_in_every_unit() {
        let root = default_symbol_library_root();
        let Some(path) = find_symbol_library_file(&root, "Device") else { return };
        let table = load_library_table(&path).unwrap();
        let sym = table.get("D_Dual_CommonAnode_AKK_Split").expect("D_Dual_CommonAnode_AKK_Split present");
        assert_eq!(sym.pins.iter().find(|p| p.number == "1").map(|p| p.unit), Some(0), "the common anode is drawn in `_0_1`");
        let units: Vec<Vec<String>> = eda_model::fp_units::unit_pin_info(sym).into_iter().map(|u| u.pins).collect();
        assert_eq!(units, vec![vec!["1".to_string(), "2".to_string()], vec!["1".to_string(), "3".to_string()]]);
    }

    /// The box of the pins of unit 1: what `eda_engine::geometry::real_symbol_bbox` takes the edges of a side with pins from.
    fn eda_engine_bbox(sym: &LibSymbol) -> (i64, i64, i64, i64) {
        let pins: Vec<&LibPin> = sym.pins.iter().filter(|p| p.unit == 0 || p.unit == 1).collect();
        let r = |v: f64| (v * 1000.0).round() as i64;
        (r(pins.iter().map(|p| p.at.x).fold(f64::INFINITY, f64::min)), r(pins.iter().map(|p| p.at.y).fold(f64::INFINITY, f64::min)), r(pins.iter().map(|p| p.at.x).fold(f64::NEG_INFINITY, f64::max)), r(pins.iter().map(|p| p.at.y).fold(f64::NEG_INFINITY, f64::max)))
    }

    #[test]
    fn extends_borrows_base_graphics_and_pins() {
        let table = parse_symbol_library(MINI_LIB).unwrap();
        let ams = table.get("AMS1117-3.3").expect("AMS1117-3.3 present");
        assert_eq!(ams.pins.len(), 3, "pins borrowed from AP1117-15");
        let vin = ams.pins.iter().find(|p| p.name == "VI").unwrap();
        assert_eq!(vin.electrical_type, "power_in");
        let vout = ams.pins.iter().find(|p| p.name == "VO").unwrap();
        assert_eq!(vout.electrical_type, "power_out");
        // Own property overrides the base's.
        assert_eq!(ams.datasheet, "http://example.com/ds1117.pdf");
    }

    #[test]
    fn power_flag_detected() {
        let table = parse_symbol_library(MINI_LIB).unwrap();
        let gnd = table.get("GND").unwrap();
        assert!(gnd.power);
        assert_eq!(gnd.pins[0].electrical_type, "power_in");
    }

    #[test]
    fn resolve_symbol_from_file() {
        let dir = std::env::temp_dir().join("eda_kicad_symbol_lib_test");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("Device.kicad_sym"), MINI_LIB).unwrap();
        let sym = resolve_symbol(&dir, "Device:R").expect("resolves");
        assert_eq!(sym.lib_id, "Device:R");
        assert_eq!(sym.pins.len(), 2);
        assert!(resolve_symbol(&dir, "Device:DoesNotExist").is_none());
        assert!(resolve_symbol(&dir, "NoSuchLib:R").is_none());
        assert!(resolve_symbol(&dir, "not_a_lib_id").is_none());
    }

    #[test]
    fn build_symbol_captures_the_reference_property_as_a_prefix() {
        let table = parse_symbol_library(MINI_LIB).unwrap();
        assert_eq!(table.get("R").unwrap().reference_prefix, "R");
        assert_eq!(table.get("GND").unwrap().reference_prefix, "#PWR", "power symbols use KiCad's own #PWR convention");
        assert_eq!(table.get("AP1117-15").unwrap().reference_prefix, "", "no Reference property in this fixture's AP1117-15 -- empty, not a guess");
    }

    #[test]
    fn list_symbols_in_library_returns_every_entry_with_a_fully_qualified_id() {
        let dir = std::env::temp_dir().join("eda_kicad_symbol_lib_list_test");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("Device.kicad_sym"), MINI_LIB).unwrap();

        let all = list_symbols_in_library(&dir, "Device");
        let ids: Vec<&str> = all.iter().map(|s| s.lib_id.as_str()).collect();
        assert_eq!(ids, vec!["Device:AMS1117-3.3", "Device:AP1117-15", "Device:GND", "Device:R"], "every symbol in the file, sorted, not just one a part already resolved");
        assert!(all.iter().all(|s| s.lib_id.starts_with("Device:")), "every entry's lib_id is fixed up, same as resolve_symbol's own doc explains the raw table needs");

        assert!(list_symbols_in_library(&dir, "NoSuchLib").is_empty(), "a library with no file is empty, not an error -- same contract as resolve_symbol");
    }

    #[test]
    fn list_symbol_libraries_finds_kicad_sym_files_only() {
        let dir = std::env::temp_dir().join("eda_kicad_symbol_lib_names_test");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("Device.kicad_sym"), MINI_LIB).unwrap();
        std::fs::write(dir.join("power.kicad_sym"), MINI_LIB).unwrap();
        std::fs::write(dir.join("README.txt"), "not a library").unwrap();

        assert_eq!(list_symbol_libraries(&dir), vec!["Device", "power"], "sorted bare names, non-.kicad_sym files ignored");
        assert!(list_symbol_libraries(Path::new("/no/such/directory/at/all")).is_empty(), "a missing root is empty, not a panic");
    }

    #[test]
    fn resolve_library_symbols_fills_model() {
        let dir = std::env::temp_dir().join("eda_kicad_symbol_lib_resolve_test");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("Device.kicad_sym"), MINI_LIB).unwrap();

        let part = |r: &str, sym: Option<&str>, pins: usize| eda_model::Part {
            reference: r.into(),
            mpn: None,
            lcsc: None,
            value: None,
            package: None,
            footprint: None,
            symbol: sym.map(String::from),
            datasheet: None,
            pins: (1..=pins).map(|n| eda_model::Pin { number: n.to_string(), name: None, kind: eda_model::PinKind::Passive }).collect(),
            body_nm: None,
            edge: None,
        };
        let mut model = ConstraintModel { parts: vec![part("R1", None, 2), part("U9", None, 20)], ..Default::default() };
        let warnings = resolve_library_symbols(&mut model, &dir);
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(model.symbols.len(), 1, "only R1 resolves to a real Device:R -- U9 (20 pins) is a synthetic generic box, never looked up");
        assert_eq!(model.symbols[0].lib_id, "Device:R");
    }

    /// The two real, task-named symbols, straight from a real KiCad
    /// install -- not `#[ignore]`d, but skipped gracefully when there is
    /// none, the same pattern `footprint_lib.rs` uses.
    #[test]
    fn loads_real_installed_symbols() {
        let root = default_symbol_library_root();
        let Some(r) = resolve_symbol(&root, "Device:R") else {
            eprintln!("KiCad symbol libraries not found at {}; skipping", root.display());
            return;
        };
        assert_eq!(r.pins.len(), 2);
        assert_eq!(r.pins[0].electrical_type, "passive");

        let ams = resolve_symbol(&root, "Regulator_Linear:AMS1117-3.3").expect("ships with KiCad");
        assert_eq!(ams.pins.len(), 3, "inherited via extends from AP1117-15");
        assert!(ams.pins.iter().any(|p| p.electrical_type == "power_out"), "VOUT pin");
        assert!(!ams.datasheet.is_empty());

        let gnd = resolve_symbol(&root, "power:GND").expect("ships with KiCad");
        assert!(gnd.power);

        let conn = resolve_symbol(&root, "Connector_Generic:Conn_01x04").expect("ships with KiCad");
        assert_eq!(conn.pins.len(), 4);
    }

    #[test]
    fn a_derived_symbol_of_a_derived_symbol_is_its_roots_drawing_with_the_fields_of_every_step() {
        let text = r##"(kicad_symbol_lib (version 20231120)
            (symbol "Root" (pin_names (offset 0) (hide yes)) (in_bom yes) (power)
                (property "Reference" "U") (property "Datasheet" "http://root") (property "Description" "root description")
                (symbol "Root_0_1" (rectangle (start -1 -1) (end 1 1)))
                (symbol "Root_1_1" (pin input line (at 0 3.81 270) (length 1.27) (name "A") (number "1")))
                (symbol "Root_2_1" (pin input line (at 0 3.81 270) (length 1.27) (name "B") (number "2"))))
            (symbol "Mid" (extends "Root") (in_bom no) (property "Datasheet" "http://mid") (property "Description" ""))
            (symbol "Leaf" (extends "Mid") (property "Reference" "") (property "Description" "leaf")))"##;
        let table = parse_symbol_library(text).unwrap();
        let leaf = &table["Leaf"];
        assert_eq!((leaf.pins.len(), leaf.graphics.len(), leaf.unit_count), (2, 1, 2), "the root's drawing and units, two levels down");
        assert_eq!(leaf.datasheet, "http://mid", "the nearest step with a text");
        assert_eq!(leaf.description, "leaf");
        assert_eq!(leaf.reference_prefix, "U", "an empty text does not override the parent's");
        assert!(leaf.power && leaf.pin_names_hidden && leaf.pin_name_offset_mm == 0.0, "the root's power flag and pin text options");
        assert!(!leaf.in_bom, "the flags come from the nearest parent");
        let mid = &table["Mid"];
        assert!(mid.in_bom, "Mid's nearest parent is the root, which is in the BOM");
        assert_eq!(table["Root"].in_bom, true);
        assert_eq!(mid.description, "root description", "Mid's empty description is the root's");
    }

    #[test]
    fn a_parent_the_file_lacks_or_a_cycle_ends_the_chain_without_looping() {
        let text = r##"(kicad_symbol_lib (version 20231120)
            (symbol "Orphan" (extends "Gone") (property "Reference" "X"))
            (symbol "A" (extends "B") (property "Reference" "A") (symbol "A_1_1" (pin input line (at 0 0 0) (length 1) (name "a") (number "1"))))
            (symbol "B" (extends "A") (property "Reference" "B")))"##;
        let table = parse_symbol_library(text).unwrap();
        assert_eq!(table["Orphan"].reference_prefix, "X");
        assert!(table.contains_key("A") && table.contains_key("B"));
    }

    // -------------------------------------------------- export_kicad_sym

    fn lib_pin(number: &str, unit: u32, body_style: u32, x: f64, y: f64, hidden: bool) -> eda_model::ir::LibrarySymbolPin {
        eda_model::ir::LibrarySymbolPin {
            id: format!("pin_{number}_{unit}_{body_style}"),
            number: number.into(),
            name: format!("N{number}"),
            electrical_type: "passive".into(),
            shape: "line".into(),
            at: eda_model::symbol::SPoint::new(x, y),
            angle_deg: 270.0,
            length_mm: 2.54,
            unit,
            body_style,
            hidden,
            name_size_mm: Some(1.27),
            number_size_mm: Some(1.27),
            alternates: Vec::new(),
        }
    }

    #[test]
    fn export_kicad_sym_round_trips_through_this_crates_own_reader() {
        let sym = eda_model::ir::LibrarySymbol {
            lib_id: "Test:RoundTrip".into(),
            reference_prefix: "U".into(),
            description: "a test symbol".into(),
            keywords: "test fixture".into(),
            datasheet: "http://example.com/ds.pdf".into(),
            power: false,
            in_bom: true,
            on_board: true,
            pin_numbers_hidden: true,
            pin_names_hidden: false,
            pin_name_offset_mm: 0.508,
            unit_count: 2,
            has_alternate_body_style: false,
            body_style_names: Vec::new(),
            footprint_filters: vec!["SOIC*".into()],
            graphics: vec![eda_model::ir::LibrarySymbolGraphic::Rectangle { id: "g1".into(), unit: 0, body_style: 1, start: eda_model::symbol::SPoint::new(-2.54, -2.54), end: eda_model::symbol::SPoint::new(2.54, 2.54), stroke_mm: 0.254, fill: eda_model::ir::LibraryFill::Background }],
            pins: vec![lib_pin("1", 1, 1, 0.0, 5.08, false), lib_pin("2", 1, 1, 0.0, -5.08, false), lib_pin("3", 2, 1, 0.0, 5.08, true)],
            published: false,
            extends: None,
            fields: vec![],
            units_locked: false,
            power_local: false,
            exclude_from_sim: false,
            exclude_from_pos_files: false,
            kicad: Default::default(),
        };

        let text = export_kicad_sym(&sym);
        let table = parse_symbol_library(&text).expect("the exported file must parse back through this crate's own reader");
        let back = table.get("RoundTrip").expect("bare symbol name, no library prefix");

        // Every unit's pins survive, including the empty-but-declared unit
        // count's own placeholder sub-block (unit 2's pin "3" here is real
        // content, but unit_count=2 with no content at all must still
        // parse -- covered by the unit-count-only case below).
        assert_eq!(back.pins.len(), 3, "pins across both declared units");
        assert!(back.pins.iter().any(|p| p.number == "1" && p.unit == 1));
        assert!(back.pins.iter().any(|p| p.number == "3" && p.unit == 2));
        assert_eq!(back.reference_prefix, "U");
        assert_eq!(back.datasheet, "http://example.com/ds.pdf");
        assert_eq!(back.description, "a test symbol");
        assert_eq!(back.graphics.len(), 1, "the shared (unit 0) rectangle");
        assert!(matches!(back.graphics[0], eda_model::symbol::SymbolGraphic::Rectangle { .. }));
    }

    #[test]
    fn export_kicad_sym_library_writes_every_symbol_into_one_file_that_parses_back() {
        let mk = |lib_id: &str, pin: &str| eda_model::ir::LibrarySymbol {
            lib_id: lib_id.into(),
            reference_prefix: "U".into(),
            description: String::new(),
            keywords: String::new(),
            datasheet: String::new(),
            power: false,
            in_bom: true,
            on_board: true,
            pin_numbers_hidden: false,
            pin_names_hidden: false,
            pin_name_offset_mm: 0.508,
            unit_count: 1,
            has_alternate_body_style: false,
            body_style_names: Vec::new(),
            footprint_filters: vec![],
            graphics: vec![],
            pins: vec![lib_pin(pin, 1, 1, 0.0, 5.08, false)],
            published: false,
            extends: None,
            fields: vec![],
            units_locked: false,
            power_local: false,
            exclude_from_sim: false,
            exclude_from_pos_files: false,
            kicad: Default::default(),
        };
        let (a, b) = (mk("eda:Alpha", "1"), mk("eda:Beta", "7"));
        let text = export_kicad_sym_library(&[&a, &b]);
        assert_eq!(text.matches("(kicad_symbol_lib").count(), 1, "one library header, not one per symbol");
        let table = parse_symbol_library(&text).expect("the library file parses");
        assert!(table.get("Alpha").unwrap().pins.iter().any(|p| p.number == "1"));
        assert!(table.get("Beta").unwrap().pins.iter().any(|p| p.number == "7"));
        // one symbol alone is the same text as before
        assert_eq!(export_kicad_sym(&a), export_kicad_sym_library(&[&a]));
        // an empty library is a valid, empty file
        assert!(parse_symbol_library(&export_kicad_sym_library(&[])).expect("empty library parses").is_empty());
    }

    #[test]
    fn a_hidden_property_is_hidden_inside_its_effects() {
        // kicad-cli refuses a library whose hidden properties carry a bare `hide` after `(effects ...)` ("Unable to load library"): the token lives inside.
        let sym = eda_model::ir::LibrarySymbol {
            lib_id: "eda:Alpha".into(),
            reference_prefix: "U".into(),
            description: "d".into(),
            keywords: String::new(),
            datasheet: String::new(),
            power: false,
            in_bom: true,
            on_board: true,
            pin_numbers_hidden: false,
            pin_names_hidden: false,
            pin_name_offset_mm: 0.508,
            unit_count: 1,
            has_alternate_body_style: false,
            body_style_names: Vec::new(),
            footprint_filters: vec![],
            graphics: vec![],
            pins: vec![],
            published: false,
            extends: None,
            fields: vec![],
            units_locked: false,
            power_local: false,
            exclude_from_sim: false,
            exclude_from_pos_files: false,
            kicad: Default::default(),
        };
        let text = export_kicad_sym(&sym);
        assert!(text.contains("(property \"Footprint\" \"\" (at 0 0 0) (effects (font (size 1.27 1.27)) (hide yes)))"), "{text}");
        assert!(text.contains("(property \"Description\" \"d\" (at 0 0 0) (effects (font (size 1.27 1.27)) (hide yes)))"), "{text}");
        assert!(!text.contains(")) hide)"), "a bare `hide` after `(effects ...)` is not KiCad syntax");
        assert!(text.contains("(property \"Reference\" \"U\" (at 0 5.08 0) (effects (font (size 1.27 1.27))))"), "{text}");
    }

    #[test]
    fn export_kicad_sym_preserves_a_declared_unit_count_even_with_nothing_drawn_on_it() {
        // `unit_count` has no field of its own in the file format (see
        // `export_kicad_sym`'s own doc) -- it is recovered only from which
        // `_<N>_1` sub-blocks exist, so a brand-new unit with no pins or
        // graphics yet must still get its own (empty) sub-block, or a
        // reader (this crate's own, or real KiCad) would silently forget
        // it was ever declared.
        let sym = eda_model::ir::LibrarySymbol { unit_count: 3, pins: vec![lib_pin("1", 1, 1, 0.0, 5.08, false)], ..eda_model::ir::LibrarySymbol::new_empty("Test:Sparse") };
        let text = export_kicad_sym(&sym);
        assert!(text.contains("\"Sparse_2_1\""), "unit 2 (declared, empty) must still get a sub-block:\n{text}");
        assert!(text.contains("\"Sparse_3_1\""), "unit 3 (declared, empty) must still get a sub-block:\n{text}");
        let table = parse_symbol_library(&text).unwrap();
        assert!(table.contains_key("Sparse"));
    }

    #[test]
    fn export_kicad_sym_writes_alternate_body_style_only_when_declared() {
        let mut sym = eda_model::ir::LibrarySymbol { has_alternate_body_style: true, ..eda_model::ir::LibrarySymbol::new_empty("Test:Alt") };
        sym.pins = vec![lib_pin("1", 1, 1, 0.0, 5.08, false), lib_pin("1", 1, 2, 0.0, -5.08, false)];
        let text = export_kicad_sym(&sym);
        assert!(text.contains("\"Alt_1_2\""), "the alternate body style's own sub-block must exist:\n{text}");
        assert!(parse_symbol_library(&text).is_ok(), "a real reader must still accept the alternate-style file");

        let without_alt = eda_model::ir::LibrarySymbol { has_alternate_body_style: false, ..eda_model::ir::LibrarySymbol::new_empty("Test:NoAlt") };
        assert!(!export_kicad_sym(&without_alt).contains("_1_2\""), "no style-2 sub-block at all when has_alternate_body_style is false");
    }

    /// UI-LEFT-3 S3-22 (`PIN_COMPARISON_VIEW::Compare`'s text sizes, `LIB_SYMBOL::Compare`'s "Exclude from position files"): a pin's name and number sizes that are
    /// not 50 mil and `(in_pos_files no)` are read into the symbol a schematic draws, and survive the design's copy of it.
    #[test]
    fn a_pins_text_sizes_and_the_position_file_flag_are_read() {
        let lib = r##"(kicad_symbol_lib (version 20241209) (generator "test")
  (symbol "Q" (exclude_from_sim no) (in_bom yes) (on_board yes) (in_pos_files no)
    (property "Reference" "Q" (at 0 0 0) (effects (font (size 1.27 1.27))))
    (property "Value" "Q" (at 0 0 0) (effects (font (size 1.27 1.27))))
    (symbol "Q_1_1"
      (pin input line (at -5.08 0 0) (length 2.54) (name "A" (effects (font (size 1.016 1.016)))) (number "1" (effects (font (size 0.8 0.8)))))
      (pin input line (at 5.08 0 180) (length 2.54) (name "B" (effects (font (size 1.27 1.27)))) (number "2" (effects (font (size 1.27 1.27)))))
    )
  )
)
"##;
        let dir = std::env::temp_dir().join(format!("eda_pin_sizes_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("q.kicad_sym");
        std::fs::write(&path, lib).unwrap();
        let sym = crate::list_symbols_in_file(&path, "q").into_iter().find(|s| s.lib_id == "q:Q").expect("the reader reads it");
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(sym.connectivity.pin_text_sizes.get("1"), Some(&(1.016, 0.8)));
        assert!(!sym.connectivity.pin_text_sizes.contains_key("2"), "50 mil is the default");
        assert!(sym.connectivity.exclude_from_pos_files);
        let copy = eda_model::ir::LibrarySymbol::from_engine_symbol(&sym);
        assert!(copy.exclude_from_pos_files);
        assert_eq!(copy.pins.iter().find(|p| p.number == "1").map(|p| (p.name_size_mm, p.number_size_mm)), Some((Some(1.016), Some(0.8))));
        assert_eq!(copy.to_engine_symbol().connectivity.pin_text_sizes, sym.connectivity.pin_text_sizes);
    }
}
