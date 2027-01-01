//! Kenshi `.mod` binary string extractor and incremental override patch writer.
//!
//! Only whitelisted human-readable string fields (`item_name` on displayable
//! item types plus text/description string properties) are extracted. Generated
//! patches are standalone incremental override `.mod` files containing ONLY
//! translated string overrides — zero non-text properties, assets, or source
//! mod mutations.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};

use crate::{GameError, Result, io};

pub const PATCH_FOLDER: &str = "Unilang_ZH_Patch";
pub const PATCH_FILENAME: &str = "Unilang_ZH_Patch.mod";

const MAX_FILE_BYTES: u64 = 512 * 1024 * 1024;
const MAX_COUNT: i32 = 1_000_000;
const MAX_STRING_BYTES: i32 = 16 * 1024 * 1024;

pub const KENSHI_PROCESSES: &[&str] = &["kenshi_x64.exe", "kenshi_gog_x64.exe", "kenshi.exe"];

pub fn is_kenshi_running() -> Option<String> {
    crate::running(KENSHI_PROCESSES)
}

pub fn patch_path(game_dir: &Path) -> PathBuf {
    game_dir
        .join("Mods")
        .join(PATCH_FOLDER)
        .join(PATCH_FILENAME)
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum KenshiField {
    Name,
    Prop(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KenshiStringEntry {
    pub mod_id: String,
    pub item_type: i32,
    pub id_number: i32,
    pub string_id: String,
    pub original_name: String,
    pub field: KenshiField,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KenshiOverrideRecord {
    pub item_type: i32,
    pub id_number: i32,
    pub string_id: String,
    pub item_name: String,
    pub renamed: bool,
    pub string_props: Vec<(String, String)>,
}

#[derive(Debug, Clone)]
pub struct KenshiModInput {
    pub id: String,
    pub name: String,
    pub path: PathBuf,
    pub enabled: bool,
}

#[derive(Debug, Clone)]
pub struct KenshiModSummary {
    pub id: String,
    pub name: String,
    pub total_units: usize,
    pub translated_units: usize,
    pub missing_units: usize,
    pub missing_chars: usize,
    pub skipped: bool,
    pub reason: Option<String>,
}

#[derive(Debug, Clone)]
pub struct KenshiOrderAnalysis {
    pub mods: Vec<KenshiModSummary>,
    pub missing: Vec<KenshiStringEntry>,
    pub total_missing_units: usize,
    pub missing_chars: usize,
}

/// Returns true if `text` contains any CJK Unified Ideograph.
pub fn contains_cjk(text: &str) -> bool {
    text.chars().any(|c| {
        matches!(
            c as u32,
            0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF | 0x20000..=0x2A6DF
        )
    })
}

fn is_translatable_name_type(item_type: i32) -> bool {
    matches!(
        item_type,
        0   // BUILDING
        | 1 // CHARACTER
        | 2 // WEAPON
        | 3 // ARMOUR
        | 4 // ITEM
        | 7 // RACE
        | 10 // FACTION
        | 13 // TOWN
        | 16 // LIMB / BODY_PART
        | 21 // RESEARCH
        | 46 // CONTAINER
        | 50 // WEAPON_MODEL
        | 51 // WEAPON_MANUFACTURER
        | 52 // SQUAD_TEMPLATE
        | 64 // NEW_GAME_STARTOFF
        | 71 // SINGLE_DIPLOMATIC_ASSAULT
        | 76 // ANIMAL_CHARACTER
        | 77 // UNIQUE_SQUAD_TEMPLATE
        | 78 // FACTION_TEMPLATE
        | 86 // NEST_ITEM
        | 87 // BELT / LANTERN_ITEM
        | 95 // BIOME_GROUP
        | 97 // FARM_DATA
        | 100 // RACE_GROUP
        | 101 // ARTIFACTS
        | 102 // MAP_ITEM
        | 104 // CULTURE / FACTION_STYLE
        | 107 // CROSSBOW
        | 111 // LIMB_REPLACEMENT
    )
}

/// Human-readable semantic label for a Kenshi FCS `item_type` ID.
pub fn item_type_label(item_type: i32) -> Option<&'static str> {
    Some(match item_type {
        0 => "building",
        1 => "character",
        2 => "weapon",
        3 => "armour",
        4 => "item",
        7 => "race",
        10 => "faction",
        13 => "town",
        16 => "limb",
        18 => "dialogue",
        19 => "dialogue_line",
        21 => "research",
        46 => "container",
        50 => "weapon_model",
        51 => "weapon_manufacturer",
        52 => "squad_template",
        62 => "building_functionality",
        64 => "game_start",
        71 => "single_diplomatic_assault",
        76 => "animal",
        77 => "unique_squad",
        78 => "faction_template",
        86 => "nest",
        87 => "belt_item",
        93 => "faction_campaign",
        95 => "biome",
        97 => "farm",
        100 => "race_group",
        101 => "artifact",
        102 => "map_item",
        104 => "culture",
        107 => "crossbow",
        111 => "limb_replacement",
        _ => return None,
    })
}

/// Strip numeric IDs and `.mod` filenames from a Kenshi unit key so LLMs only
/// see clean semantic context (e.g. `7:1535793-NPC enjoys more shopping.mod:name` -> `race:name`).
pub fn sanitize_key_hint(raw_key: &str) -> String {
    let trimmed = raw_key.trim();
    if let Some((type_part, rest)) = trimmed.split_once(':')
        && let Ok(item_type) = type_part.parse::<i32>()
    {
        let field = rest
            .rsplit_once(':')
            .map(|(_, f)| f.trim())
            .filter(|f| !f.is_empty());
        let kind = item_type_label(item_type)
            .map(str::to_owned)
            .unwrap_or_else(|| format!("type_{item_type}"));
        return match field {
            Some(f) => format!("{kind}:{f}"),
            None => kind,
        };
    }
    trimmed.to_owned()
}

fn is_translatable_prop_key(item_type: i32, key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "description" | "text" | "title" | "notes" | "word" | "name"
    ) {
        return true;
    }
    if matches!(
        (item_type, lower.as_str()),
        (
            0,
            "building category" | "building group" | "inventory content name"
        ) | (13, "unexplored name")
            | (21, "category")
            | (51, "company description")
            | (52, "building name")
            | (62, "string")
            | (64, "difficulty" | "style")
            | (93, "display name")
    ) {
        return true;
    }
    // Dialogue lines & word swaps use `text0`, `text1`, ...
    if let Some(rest) = lower.strip_prefix("text")
        && !rest.is_empty()
        && rest.chars().all(|c| c.is_ascii_digit())
    {
        return true;
    }
    false
}

fn looks_like_translatable_text(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return false;
    }
    if !trimmed.chars().any(|c| c.is_alphabetic()) {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    !(lower.contains('\\')
        || lower.starts_with("data/")
        || lower.ends_with(".dds")
        || lower.ends_with(".mesh")
        || lower.ends_with(".png")
        || lower.ends_with(".tga")
        || lower.ends_with(".wav")
        || lower.ends_with(".ogg")
        || lower.ends_with(".xml")
        || lower.ends_with(".mod"))
}

struct Cursor<'a> {
    buf: &'a [u8],
    offset: usize,
    path: &'a Path,
}

impl<'a> Cursor<'a> {
    fn fmt_err(&self, msg: impl Into<String>) -> GameError {
        GameError::Format {
            path: self.path.to_path_buf(),
            msg: msg.into(),
        }
    }

    fn read_i32(&mut self) -> Result<i32> {
        if self.offset + 4 > self.buf.len() {
            return Err(self.fmt_err("unexpected EOF reading i32"));
        }
        let v = i32::from_le_bytes(self.buf[self.offset..self.offset + 4].try_into().unwrap());
        self.offset += 4;
        Ok(v)
    }

    fn read_count(&mut self) -> Result<usize> {
        let count = self.read_i32()?;
        if !(0..=MAX_COUNT).contains(&count) {
            return Err(self.fmt_err(format!("invalid count {count}")));
        }
        Ok(count as usize)
    }

    fn read_string(&mut self) -> Result<String> {
        let len = self.read_i32()?;
        if !(0..=MAX_STRING_BYTES).contains(&len) {
            return Err(self.fmt_err(format!("invalid string length {len}")));
        }
        if len == 0 {
            return Ok(String::new());
        }
        let len = len as usize;
        if self.offset + len > self.buf.len() {
            return Err(self.fmt_err("unexpected EOF reading string"));
        }
        let s = String::from_utf8_lossy(&self.buf[self.offset..self.offset + len]).into_owned();
        self.offset += len;
        Ok(s)
    }

    fn skip(&mut self, n: usize) -> Result<()> {
        if self.offset + n > self.buf.len() {
            return Err(self.fmt_err("unexpected EOF skipping bytes"));
        }
        self.offset += n;
        Ok(())
    }
}

/// Extract whitelisted translatable strings from a Kenshi `.mod` binary file.
pub fn parse_kenshi_mod_strings(path: &Path, mod_id: &str) -> Result<Vec<KenshiStringEntry>> {
    let meta = fs::metadata(path).map_err(io(path))?;
    if meta.len() > MAX_FILE_BYTES {
        return Err(GameError::Format {
            path: path.to_path_buf(),
            msg: format!("file too large ({} bytes)", meta.len()),
        });
    }
    let buf = fs::read(path).map_err(io(path))?;
    let mut cur = Cursor {
        buf: &buf,
        offset: 0,
        path,
    };

    let file_version = cur.read_i32()?;
    if file_version <= 15 {
        return Err(cur.fmt_err(format!("unsupported .mod version {file_version}")));
    }
    if file_version >= 17 {
        let header_len = cur.read_i32()?;
        if header_len < 0 || 8usize.saturating_add(header_len as usize) > buf.len() {
            return Err(cur.fmt_err(format!("invalid v17 header length {header_len}")));
        }
        cur.offset = 8 + header_len as usize;
    } else {
        let _version = cur.read_i32()?;
        let _author = cur.read_string()?;
        let _description = cur.read_string()?;
        let _dependencies = cur.read_string()?;
        let _references = cur.read_string()?;
    }
    let _last_id = cur.read_i32()?;

    let item_count = cur.read_count()?;
    let mut entries = Vec::new();

    for _ in 0..item_count {
        let _legacy_id = cur.read_i32()?;
        let item_type = cur.read_i32()?;
        let id_number = cur.read_i32()?;
        let item_name = cur.read_string()?;
        let string_id = cur.read_string()?;
        let _flags = cur.read_i32()?;

        if !string_id.is_empty()
            && is_translatable_name_type(item_type)
            && looks_like_translatable_text(&item_name)
        {
            entries.push(KenshiStringEntry {
                mod_id: mod_id.to_string(),
                item_type,
                id_number,
                string_id: string_id.clone(),
                original_name: item_name.clone(),
                field: KenshiField::Name,
                text: item_name.clone(),
            });
        }

        // Bools
        let bool_count = cur.read_count()?;
        for _ in 0..bool_count {
            let _ = cur.read_string()?;
            cur.skip(1)?;
        }
        // Floats
        let float_count = cur.read_count()?;
        for _ in 0..float_count {
            let _ = cur.read_string()?;
            cur.skip(4)?;
        }
        // Ints
        let int_count = cur.read_count()?;
        for _ in 0..int_count {
            let _ = cur.read_string()?;
            cur.skip(4)?;
        }
        // Vec3s
        let vec3_count = cur.read_count()?;
        for _ in 0..vec3_count {
            let _ = cur.read_string()?;
            cur.skip(12)?;
        }
        // Quats
        let quat_count = cur.read_count()?;
        for _ in 0..quat_count {
            let _ = cur.read_string()?;
            cur.skip(16)?;
        }
        // Strings
        let str_count = cur.read_count()?;
        for _ in 0..str_count {
            let key = cur.read_string()?;
            let value = cur.read_string()?;
            if !string_id.is_empty()
                && is_translatable_prop_key(item_type, &key)
                && looks_like_translatable_text(&value)
            {
                entries.push(KenshiStringEntry {
                    mod_id: mod_id.to_string(),
                    item_type,
                    id_number,
                    string_id: string_id.clone(),
                    original_name: item_name.clone(),
                    field: KenshiField::Prop(key),
                    text: value,
                });
            }
        }
        // Files
        let file_count = cur.read_count()?;
        for _ in 0..file_count {
            let _ = cur.read_string()?;
            let _ = cur.read_string()?;
        }
        // Reference sections
        let section_count = cur.read_count()?;
        for _ in 0..section_count {
            let _ = cur.read_string()?;
            let ref_count = cur.read_count()?;
            for _ in 0..ref_count {
                let _ = cur.read_string()?;
                cur.skip(12)?;
            }
        }
        // Instances
        let instance_count = cur.read_count()?;
        for _ in 0..instance_count {
            let _ = cur.read_string()?;
            let _ = cur.read_string()?;
            cur.skip(28)?;
            let state_count = cur.read_count()?;
            for _ in 0..state_count {
                let _ = cur.read_string()?;
            }
        }
    }

    Ok(entries)
}

fn write_i32(out: &mut Vec<u8>, v: i32) {
    out.extend_from_slice(&v.to_le_bytes());
}

fn write_string(out: &mut Vec<u8>, s: &str) {
    // Kenshi .mod length prefixes are UTF-8 byte lengths (not char counts).
    write_i32(out, s.len() as i32);
    out.extend_from_slice(s.as_bytes());
}

/// Write a standalone incremental override `.mod` containing ONLY translated
/// string records. Written atomically via `.tmp` + `rename`.
pub fn write_kenshi_patch_mod(
    path: &Path,
    dependencies: &[String],
    overrides: &[KenshiOverrideRecord],
) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(io(parent))?;
    }

    let mut out = Vec::with_capacity(4096 + overrides.len() * 128);
    // Header v16 (universally compatible across Kenshi versions).
    write_i32(&mut out, 16);
    write_i32(&mut out, 1);
    write_string(&mut out, "Unilang");
    write_string(
        &mut out,
        "Auto-generated Chinese translation patch by Unilang. Place at the bottom of your load order.",
    );
    write_string(&mut out, &dependencies.join(","));
    write_string(&mut out, "");
    write_i32(&mut out, 0); // last_id
    write_i32(&mut out, overrides.len() as i32);

    for rec in overrides {
        write_i32(&mut out, 0); // legacy_id
        write_i32(&mut out, rec.item_type);
        write_i32(&mut out, rec.id_number);
        write_string(&mut out, &rec.item_name);
        write_string(&mut out, &rec.string_id);
        let flags: i32 = if rec.renamed {
            0x8000_0003u32 as i32
        } else {
            0x8000_0001u32 as i32
        };
        write_i32(&mut out, flags); // Kenshi v16 override flags (MODIFIED | optional RENAMED)

        write_i32(&mut out, 0); // bools
        write_i32(&mut out, 0); // floats
        write_i32(&mut out, 0); // ints
        write_i32(&mut out, 0); // vec3s
        write_i32(&mut out, 0); // quats

        write_i32(&mut out, rec.string_props.len() as i32);
        for (k, v) in &rec.string_props {
            write_string(&mut out, k);
            write_string(&mut out, v);
        }

        write_i32(&mut out, 0); // files
        write_i32(&mut out, 0); // reference sections
        write_i32(&mut out, 0); // instances
    }

    let tmp = path.with_extension("mod.tmp");
    fs::write(&tmp, &out).map_err(io(&tmp))?;
    // std rename 在 Windows 上同样替换已有文件；先删旧补丁再 rename 会在
    // 两步之间崩溃/失败时把已有补丁弄丢，只剩 marker。
    if let Err(e) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(io(path)(e));
    }

    // Write Unilang pack marker so Unilang recognizes this folder as managed.
    if let Some(parent) = path.parent() {
        let marker = parent.join(crate::PACK_MARKER);
        let _ = fs::write(marker, "unilang-kenshi-zh-patch\n");
    }
    Ok(())
}

/// Group translated entries by `(item_type, string_id)` into compact override records.
pub fn build_override_records(
    translated: &[(KenshiStringEntry, String)],
) -> Vec<KenshiOverrideRecord> {
    let mut grouped: BTreeMap<(i32, String), KenshiOverrideRecord> = BTreeMap::new();
    for (entry, zh) in translated {
        let key = (entry.item_type, entry.string_id.clone());
        let rec = grouped.entry(key).or_insert_with(|| KenshiOverrideRecord {
            item_type: entry.item_type,
            id_number: entry.id_number,
            string_id: entry.string_id.clone(),
            item_name: entry.original_name.clone(),
            renamed: false,
            string_props: Vec::new(),
        });
        match &entry.field {
            KenshiField::Name => {
                rec.item_name = zh.clone();
                rec.renamed = true;
            }
            KenshiField::Prop(prop) => {
                if let Some(existing) = rec.string_props.iter_mut().find(|(k, _)| k == prop) {
                    existing.1 = zh.clone();
                } else {
                    rec.string_props.push((prop.clone(), zh.clone()));
                }
            }
        }
    }
    grouped.into_values().collect()
}

/// Identity of a field for load-order override resolution. The translatable
/// prop whitelist (`is_translatable_prop_key`) matches keys case-insensitively,
/// so override identity must too — otherwise a later mod writing `Description`
/// would not supersede an earlier mod's `description`. The entry itself keeps
/// its original key spelling for patch writing.
fn field_identity(field: &KenshiField) -> KenshiField {
    match field {
        KenshiField::Name => KenshiField::Name,
        KenshiField::Prop(key) => KenshiField::Prop(key.to_ascii_lowercase()),
    }
}

/// Analyze an ordered list of Kenshi mods to find untranslated strings.
///
/// Later mods in the list override earlier ones for the same `(item_type,
/// string_id, field)`. If a later third-party Chinese patch provides CJK text
/// for an entry, that entry is treated as already translated and skipped.
pub fn analyze_load_order(mods: &[KenshiModInput], exclude_ids: &[String]) -> KenshiOrderAnalysis {
    let mut parsed_by_mod: Vec<(usize, Vec<KenshiStringEntry>)> = Vec::new();
    let mut summaries: Vec<KenshiModSummary> = Vec::with_capacity(mods.len());
    // Effective winner (mod_index, entry_index, text) for each
    // `(item_type, string_id, field)`. The entry index matters: the same
    // field can occur more than once inside one mod file (a later record
    // overriding an earlier one), and only the winning occurrence is live.
    let mut winners: HashMap<(i32, String, KenshiField), (usize, usize, String)> = HashMap::new();

    for (idx, m) in mods.iter().enumerate() {
        let lower_id = m.id.to_ascii_lowercase();
        if !m.enabled {
            summaries.push(KenshiModSummary {
                id: m.id.clone(),
                name: m.name.clone(),
                total_units: 0,
                translated_units: 0,
                missing_units: 0,
                missing_chars: 0,
                skipped: true,
                reason: Some("disabled".into()),
            });
            continue;
        }
        if lower_id == PATCH_FILENAME.to_ascii_lowercase() {
            summaries.push(KenshiModSummary {
                id: m.id.clone(),
                name: m.name.clone(),
                total_units: 0,
                translated_units: 0,
                missing_units: 0,
                missing_chars: 0,
                skipped: true,
                reason: Some("unilang_patch".into()),
            });
            continue;
        }
        if exclude_ids
            .iter()
            .any(|ex| ex.eq_ignore_ascii_case(&m.id) || ex.eq_ignore_ascii_case(&m.name))
        {
            summaries.push(KenshiModSummary {
                id: m.id.clone(),
                name: m.name.clone(),
                total_units: 0,
                translated_units: 0,
                missing_units: 0,
                missing_chars: 0,
                skipped: true,
                reason: Some("excluded".into()),
            });
            continue;
        }

        match parse_kenshi_mod_strings(&m.path, &m.id) {
            Ok(entries) => {
                for (entry_idx, e) in entries.iter().enumerate() {
                    winners.insert(
                        (e.item_type, e.string_id.clone(), field_identity(&e.field)),
                        (idx, entry_idx, e.text.clone()),
                    );
                }
                summaries.push(KenshiModSummary {
                    id: m.id.clone(),
                    name: m.name.clone(),
                    total_units: entries.len(),
                    translated_units: 0,
                    missing_units: 0,
                    missing_chars: 0,
                    skipped: false,
                    reason: None,
                });
                parsed_by_mod.push((idx, entries));
            }
            Err(err) => {
                summaries.push(KenshiModSummary {
                    id: m.id.clone(),
                    name: m.name.clone(),
                    total_units: 0,
                    translated_units: 0,
                    missing_units: 0,
                    missing_chars: 0,
                    skipped: true,
                    reason: Some(err.to_string()),
                });
            }
        }
    }

    let mut missing = Vec::new();
    let mut total_missing_units = 0usize;
    let mut missing_chars = 0usize;

    for (idx, entries) in parsed_by_mod {
        let mut translated = 0usize;
        let mut mod_missing = 0usize;
        let mut mod_chars = 0usize;

        for (entry_idx, e) in entries.into_iter().enumerate() {
            let key = (e.item_type, e.string_id.clone(), field_identity(&e.field));
            let Some((winner_idx, winner_entry_idx, winner_text)) = winners.get(&key) else {
                continue;
            };
            let is_winner = *winner_idx == idx && *winner_entry_idx == entry_idx;
            if is_winner && !contains_cjk(winner_text) {
                let chars = e.text.chars().count();
                mod_missing += 1;
                mod_chars += chars;
                total_missing_units += 1;
                missing_chars += chars;
                missing.push(e);
            } else {
                // Superseded by the winning occurrence (a later mod, or a
                // later record in the same mod), or the winner already
                // carries CJK text; counted on the winner instead.
                translated += 1;
            }
        }
        summaries[idx].translated_units = translated;
        summaries[idx].missing_units = mod_missing;
        summaries[idx].missing_chars = mod_chars;
    }

    KenshiOrderAnalysis {
        mods: summaries,
        missing,
        total_missing_units,
        missing_chars,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(tag: &str) -> PathBuf {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "unilang-kenshi-test-{tag}-{}-{unique}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write_sample_mod(path: &Path, file_version: i32, weapon_name: &str, desc: &str) {
        let mut out = Vec::new();
        write_i32(&mut out, file_version);
        if file_version >= 17 {
            let mut hdr = Vec::new();
            write_i32(&mut hdr, 2);
            write_string(&mut hdr, "Author");
            write_string(&mut hdr, "Sample mod");
            write_string(&mut hdr, "gamedata.base");
            write_string(&mut hdr, "");
            write_i32(&mut hdr, 0);
            write_i32(&mut hdr, 0);
            hdr.push(0);
            write_i32(&mut out, hdr.len() as i32);
            out.extend_from_slice(&hdr);
        } else {
            write_i32(&mut out, 2);
            write_string(&mut out, "Author");
            write_string(&mut out, "Sample mod");
            write_string(&mut out, "gamedata.base");
            write_string(&mut out, "");
        }
        write_i32(&mut out, 10);
        write_i32(&mut out, 1); // 1 record

        // Record 0: WEAPON (item_type = 2)
        write_i32(&mut out, 0);
        write_i32(&mut out, 2);
        write_i32(&mut out, 77);
        write_string(&mut out, weapon_name);
        write_string(&mut out, "100-Sample.mod");
        write_i32(&mut out, 0);

        // 1 bool
        write_i32(&mut out, 1);
        write_string(&mut out, "is_heavy");
        out.push(1);
        // 1 float
        write_i32(&mut out, 1);
        write_string(&mut out, "weight");
        out.extend_from_slice(&4.5f32.to_le_bytes());
        // 1 int
        write_i32(&mut out, 1);
        write_string(&mut out, "value");
        write_i32(&mut out, 1200);
        // 0 vec3, 0 quat
        write_i32(&mut out, 0);
        write_i32(&mut out, 0);
        // 2 strings (1 translatable, 1 technical path that must be ignored)
        write_i32(&mut out, 2);
        write_string(&mut out, "description");
        write_string(&mut out, desc);
        write_string(&mut out, "mesh_tag");
        write_string(&mut out, "data/weapons/katana.mesh");
        // 0 files, 0 sections, 0 instances
        write_i32(&mut out, 0);
        write_i32(&mut out, 0);
        write_i32(&mut out, 0);

        fs::write(path, out).unwrap();
    }

    #[test]
    fn roundtrip_incremental_patch_preserves_utf8_byte_lengths_and_offsets() {
        let dir = temp_dir("roundtrip");
        let src = dir.join("Sample.mod");
        write_sample_mod(&src, 17, "Desert Katana", "A sharp desert blade.");

        let extracted = parse_kenshi_mod_strings(&src, "Sample.mod").unwrap();
        assert_eq!(extracted.len(), 2);
        assert_eq!(extracted[0].field, KenshiField::Name);
        assert_eq!(extracted[0].text, "Desert Katana");
        assert_eq!(extracted[1].field, KenshiField::Prop("description".into()));
        assert_eq!(extracted[1].text, "A sharp desert blade.");

        let translated = vec![
            (extracted[0].clone(), "沙漠武士刀".to_string()),
            (extracted[1].clone(), "一把锋利的沙漠之刃。".to_string()),
        ];
        let overrides = build_override_records(&translated);
        assert_eq!(overrides.len(), 1);

        let patch = dir.join(PATCH_FILENAME);
        write_kenshi_patch_mod(&patch, &["Sample.mod".into()], &overrides).unwrap();

        let reparsed = parse_kenshi_mod_strings(&patch, PATCH_FILENAME).unwrap();
        assert_eq!(reparsed.len(), 2);
        assert_eq!(reparsed[0].string_id, "100-Sample.mod");
        assert_eq!(reparsed[0].item_type, 2);
        assert_eq!(reparsed[0].text, "沙漠武士刀");
        assert_eq!(reparsed[1].text, "一把锋利的沙漠之刃。");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn patch_overwrite_replaces_and_failure_keeps_old_patch() {
        let dir = temp_dir("overwrite");
        let patch = dir.join(PATCH_FILENAME);
        let rec = |name: &str| {
            vec![KenshiOverrideRecord {
                item_type: 2,
                id_number: 77,
                string_id: "100-Sample.mod".into(),
                item_name: name.into(),
                renamed: true,
                string_props: Vec::new(),
            }]
        };
        write_kenshi_patch_mod(&patch, &["Sample.mod".into()], &rec("旧刀")).unwrap();
        // 健康路径：覆盖已有补丁。
        write_kenshi_patch_mod(&patch, &["Sample.mod".into()], &rec("新刀")).unwrap();
        let entries = parse_kenshi_mod_strings(&patch, PATCH_FILENAME).unwrap();
        assert_eq!(entries[0].text, "新刀");
        assert!(!dir.join("Unilang_ZH_Patch.mod.tmp").exists(), "临时文件不残留");

        // 失败路径：临时路径被目录占用，旧补丁必须原样保留。
        let before = fs::read(&patch).unwrap();
        fs::create_dir(dir.join("Unilang_ZH_Patch.mod.tmp")).unwrap();
        let bad = write_kenshi_patch_mod(&patch, &["Sample.mod".into()], &rec("坏刀"));
        assert!(bad.is_err());
        assert_eq!(fs::read(&patch).unwrap(), before);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn later_chinese_mod_marks_earlier_strings_as_translated() {
        let dir = temp_dir("coverage");
        let base = dir.join("Base.mod");
        let cn = dir.join("Base_CN.mod");
        write_sample_mod(&base, 16, "Desert Katana", "A sharp desert blade.");
        write_sample_mod(&cn, 16, "沙漠武士刀", "一把锋利的沙漠之刃。");

        let analysis = analyze_load_order(
            &[
                KenshiModInput {
                    id: "Base.mod".into(),
                    name: "Base".into(),
                    path: base,
                    enabled: true,
                },
                KenshiModInput {
                    id: "Base_CN.mod".into(),
                    name: "Base CN".into(),
                    path: cn,
                    enabled: true,
                },
            ],
            &[],
        );

        assert_eq!(analysis.total_missing_units, 0);
        assert_eq!(analysis.mods[0].translated_units, 2);
        assert_eq!(analysis.mods[0].missing_units, 0);

        let _ = fs::remove_dir_all(&dir);
    }

    /// Write a v16 mod with one WEAPON record per `(name, desc_key, desc)`
    /// tuple, all sharing string_id `100-Sample.mod`.
    fn write_mod_records(path: &Path, records: &[(&str, &str, &str)]) {
        let mut out = Vec::new();
        write_i32(&mut out, 16);
        write_i32(&mut out, 2);
        write_string(&mut out, "Author");
        write_string(&mut out, "Sample mod");
        write_string(&mut out, "gamedata.base");
        write_string(&mut out, "");
        write_i32(&mut out, 10);
        write_i32(&mut out, records.len() as i32);
        for (name, desc_key, desc) in records {
            write_i32(&mut out, 0);
            write_i32(&mut out, 2); // WEAPON
            write_i32(&mut out, 77);
            write_string(&mut out, name);
            write_string(&mut out, "100-Sample.mod");
            write_i32(&mut out, 0);
            // 0 bools/floats/ints/vec3s/quats
            for _ in 0..5 {
                write_i32(&mut out, 0);
            }
            write_i32(&mut out, 1); // 1 string prop
            write_string(&mut out, desc_key);
            write_string(&mut out, desc);
            // 0 files/sections/instances
            for _ in 0..3 {
                write_i32(&mut out, 0);
            }
        }
        fs::write(path, out).unwrap();
    }

    fn mod_input(id: &str, path: PathBuf) -> KenshiModInput {
        KenshiModInput {
            id: id.into(),
            name: id.into(),
            path,
            enabled: true,
        }
    }

    #[test]
    fn duplicate_field_in_one_mod_only_winning_occurrence_is_missing() {
        let dir = temp_dir("dup-in-mod");
        let src = dir.join("Sample.mod");
        // Same item twice in one file: the later record is the live one.
        write_mod_records(
            &src,
            &[
                ("Katana", "description", "Old text."),
                ("Katana", "description", "New text."),
            ],
        );

        let analysis = analyze_load_order(&[mod_input("Sample.mod", src)], &[]);
        assert_eq!(analysis.total_missing_units, 2);
        let texts: Vec<&str> = analysis.missing.iter().map(|e| e.text.as_str()).collect();
        assert_eq!(texts, ["Katana", "New text."]);
        assert_eq!(analysis.mods[0].missing_units, 2);
        assert_eq!(analysis.mods[0].translated_units, 2); // superseded occurrences

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn duplicate_field_in_one_mod_cjk_winner_covers_earlier_english() {
        let dir = temp_dir("dup-cjk");
        let src = dir.join("Sample.mod");
        write_mod_records(
            &src,
            &[
                ("武士刀", "description", "A sharp blade."),
                ("武士刀", "description", "一把锋利的刀。"),
            ],
        );

        let analysis = analyze_load_order(&[mod_input("Sample.mod", src)], &[]);
        assert_eq!(analysis.total_missing_units, 0);
        assert_eq!(analysis.mods[0].translated_units, 4);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn prop_key_case_variant_still_overrides() {
        let dir = temp_dir("case-variant");
        let base = dir.join("Base.mod");
        let cn = dir.join("Base_CN.mod");
        write_mod_records(&base, &[("Katana", "description", "A sharp blade.")]);
        // Whitelist matches prop keys case-insensitively; override identity
        // must too, or this Chinese text would not cover the base entry.
        write_mod_records(&cn, &[("武士刀", "Description", "一把锋利的刀。")]);

        let analysis = analyze_load_order(
            &[
                mod_input("Base.mod", base),
                mod_input("Base_CN.mod", cn),
            ],
            &[],
        );
        assert_eq!(analysis.total_missing_units, 0);
        assert_eq!(analysis.mods[0].missing_units, 0);

        // Healthy counterpart: a lone case-variant key is still extracted
        // and reported missing with its original spelling preserved.
        let solo = dir.join("Solo.mod");
        write_mod_records(&solo, &[("Katana", "Description", "A sharp blade.")]);
        let analysis = analyze_load_order(&[mod_input("Solo.mod", solo)], &[]);
        assert_eq!(analysis.total_missing_units, 2);
        assert_eq!(
            analysis.missing[1].field,
            KenshiField::Prop("Description".into())
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn item_type_labels_match_verified_fcs_ids() {
        assert_eq!(item_type_label(18), Some("dialogue"));
        assert_eq!(item_type_label(19), Some("dialogue_line"));
        assert_eq!(item_type_label(62), Some("building_functionality"));
        assert_eq!(item_type_label(71), Some("single_diplomatic_assault"));
        assert_eq!(item_type_label(93), Some("faction_campaign"));
        // WORD_SWAPS (84) holds /TOKEN/ placeholders and must not be extracted as translatable names.
        assert!(!is_translatable_name_type(84));
    }
}
