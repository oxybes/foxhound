//! A title profile: what the engine knows of one title, read at start from a
//! file kept outside the repository (`docs/title-profile-format.md`).
//!
//! The engine is generic; everything that knows one title lives in a profile:
//! patch sites in its executable (each guarded by a hash of the stock bytes,
//! applied group by group, all or nothing), its shaders by identity with the
//! role each plays for the engine, and named data tables. Without a profile
//! the engine runs the title as generically as it can.
//!
//! A profile is for one executable, named by the BLAKE3 hash of its file.
//! One for another executable (a changed or updated copy) is used for its
//! shaders' roles and its tables only, never for its patch groups or places
//! (`VICTORY_PROFILE_ANY_EXE=0`, `off`, `false` or `no`: refused whole); a
//! group whose stock bytes differ is skipped whole; a table whose hash differs
//! is refused. Each refusal is said once, with file names and hashes, never
//! title words.

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// The format number this engine reads.
pub const FORMAT: u32 = 1;

/// The name of a profile file.
pub const FILE: &str = "profile.toml";

/// The roles a shader can play for the engine. A role names what the engine
/// does with the shader, never what the title calls it. Families end in `.`:
/// any role under them is accepted (`ambient.depth`, `water.light`, `pass.3`).
pub const ROLES: &[&str] = &[
    "lds_unbounded",
    "bake",
    "bake_geometry",
    "interface_composite",
    "scene_kernel_64",
    "wave_wide",
    "wave_wide_refused",
    "meet_lowering",
    "tile_list_append",
    "tiled_light_writers",
    "tile_list_local_plain",
    "shadow_rays",
    "leave_out",
    "early_pipeline",
    "scene_input",
    "face_shapes",
    "rt_resolve",
    "probe_ray_activation",
    "cull_census",
    "ambient.",
    "water.",
    "pass.",
];

/// Defines the two role lists an install reads, and their union in the order
/// the engine's role count is written: the roles an install refuses a profile
/// for leaving empty, then the ones it only reports.
macro_rules! role_lists {
    (
        refuse: $(($rrole:literal, $rcost:literal),)*
        report: $(($prole:literal, $pcost:literal),)*
    ) => {
        /// The roles whose absence an install refuses: the engine asks for one
        /// while the title runs, and a profile that names no shader for it
        /// turns a feature off silently, so the install stops (unless
        /// `--allow-empty-roles`) rather than let a frame lose it
        /// ([`Refused::EmptyRoles`]). Each with what leaving it empty costs.
        pub const REFUSE_EMPTY_ROLES: &[(&str, &str)] = &[$(($rrole, $rcost)),*];

        /// The roles the engine reads at run time whose absence loses nothing
        /// a profile can supply: an install and a run name each with its cost
        /// and go on. `lds_unbounded` is read in a normal run
        /// (`shader_cache.rs`, where `VICTORY_LDS_UNBOUNDED` is on unless it
        /// is `0`); leaving it empty keeps the programs' shared-memory bounds
        /// checks, the conservative behaviour. We cannot fill it because its
        /// 25 program hashes are private to upstream's profile, so it stays
        /// report-only for that reason, not because the role is unread.
        /// `probe_ray_activation` is read only when `VICTORY_ACTIVATE_RAYS=0`,
        /// which nothing sets (`pipeline/make.rs`).
        pub const REPORT_ONLY_ROLES: &[(&str, &str)] = &[$(($prole, $pcost)),*];

        /// Both lists: the engine's role count, what `roles=<n>/<N>` counts a
        /// profile against. An install refuses only [`REFUSE_EMPTY_ROLES`];
        /// the rest are said and the install goes on.
        pub const LOAD_BEARING_ROLES: &[(&str, &str)] = &[$(($rrole, $rcost),)* $(($prole, $pcost),)*];
    };
}

role_lists! {
    refuse:
        ("bake", "the textures a bake's pixel shaders pick by index are not uploaded before they draw, and their pipelines are not made at creation"),
        ("bake_geometry", "pixel shaders of a bake are not caught by its geometry stage, so their textures are not uploaded"),
        ("face_shapes", "the character's face is lost for the scene: its blend-shape program is not made at first use, and its once-only dispatch is dropped"),
        ("interface_composite", "frame generation cannot tell the picture before the interface apart, so the interface is generated too"),
        ("scene_input", "a first-scene producer is made when the first frame needs it, and that frame can miss it"),
        ("leave_out", "no pipeline of the role is left out: all of them are made and compiled"),
        ("rt_resolve", "hit resolves are not left out while ray tracing is skipped, and clog the cold compile queue"),
        ("ambient.resolve", "the stand-in for indirect light has no reflection resolve input"),
        ("ambient.radiance", "the stand-in for indirect light has no radiance input"),
        ("ambient.air", "the stand-in for indirect light has no air input"),
        ("ambient.miss", "the stand-in for indirect light has no miss input"),
        ("water.leave_out", "VICTORY_WATER_LEAVE_OUT=1 leaves nothing out: the water programs run"),
    report:
        ("lds_unbounded", "the programs keep their shared-memory bounds checks instead of the title's own reads"),
        ("probe_ray_activation", "the activation pass keeps running with VICTORY_ACTIVATE_RAYS=0, which is the safe side: leaving it out is what took screens a magenta cast"),
}

/// The roles that decide how a shader is translated: they, and the code
/// patches, make the profile's [`Profile::translation_key`].
pub const TRANSLATOR_ROLES: &[&str] =
    &["scene_kernel_64", "wave_wide", "wave_wide_refused", "meet_lowering", "tile_list_append", "tiled_light_writers", "tile_list_local_plain", "shadow_rays", "lds_unbounded"];

/// The roles the translator matches by container digest only (it has no
/// other identity at hand).
const DIGEST_ROLES: &[&str] =
    &["scene_kernel_64", "wave_wide", "wave_wide_refused", "meet_lowering", "tile_list_append", "tiled_light_writers", "tile_list_local_plain"];

/// The roles matched by a shader's name only (with the `ambient.` family).
const NAME_ROLES: &[&str] = &["shadow_rays", "rt_resolve", "probe_ray_activation"];

/// Whether a shader told by `id` can ever be matched in `role`: the
/// translator's digest roles ([`DIGEST_ROLES`]) by digest; [`NAME_ROLES`]
/// and `ambient.*` by name; the rest by the engine's hash.
fn kind_fits(role: &str, id: ShaderId) -> bool {
    let digest_role = DIGEST_ROLES.contains(&role);
    let name_role = NAME_ROLES.contains(&role) || role.starts_with("ambient.");
    match id {
        ShaderId::Digest(_) => digest_role,
        ShaderId::Name { .. } => name_role,
        ShaderId::Hash(_) => !digest_role && !name_role,
    }
}

/// How a role's shaders are told, for the docs and the lines.
pub fn identity_of(role: &str) -> &'static str {
    if DIGEST_ROLES.contains(&role) {
        "digest"
    } else if NAME_ROLES.contains(&role) || role.starts_with("ambient.") {
        "name"
    } else {
        "hash"
    }
}

fn kind_word(id: ShaderId) -> &'static str {
    match id {
        ShaderId::Hash(_) => "hash",
        ShaderId::Digest(_) => "digest",
        ShaderId::Name { .. } => "name",
    }
}

/// Whether `role` is one the engine knows ([`ROLES`]).
pub fn known_role(role: &str) -> bool {
    ROLES.iter().any(|&known| plays_known(known, role))
}

/// Whether `role` is the known role (or a role of the known family) `known`.
fn plays_known(known: &str, role: &str) -> bool {
    if let Some(family) = known.strip_suffix('.') { role.len() > family.len() + 1 && role.starts_with(known) } else { role == known }
}

/// How a shader is told: the engine's 16-hex hash of its program; the
/// 16-byte digest its container carries (what the translator has at hand);
/// or the length and FNV-1a hash of its name.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ShaderId {
    Hash(u64),
    Digest([u8; 16]),
    Name { len: u32, fnv: u64 },
}

/// A patch of a shader's own code before translation: at `offset` in the
/// program, the bytes `expect` are replaced by `replace` (both the same
/// length). A shader whose bytes there differ is left as it is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CodePatch {
    pub offset: u32,
    pub expect: Vec<u8>,
    pub replace: Vec<u8>,
}

/// The values a patch template can ask for, each filled in by the engine
/// from its own settings (never from the profile), with its width:
/// `rate` and `sim_rate` (the frame rate the program is given, and the rate
/// its shortest timer step is made of: the same, or 1000 for no limit),
/// `output_width` and `output_height` (the display mode), `scanout_bytes`
/// (the scanout buffers' reservation for that mode), `scene_scale` (the
/// scene's scale of the output), `upscaler_mode` and `upscaler_scale` (the
/// FidelityFX quality mode and its scale), `max_step` (the longest step the
/// program's timers take, in seconds).
pub const VALUES: &[(&str, Width)] = &[
    ("rate", Width::U32),
    ("sim_rate", Width::U32),
    ("output_width", Width::U32),
    ("output_height", Width::U32),
    ("scanout_bytes", Width::U32),
    ("scene_scale", Width::F32),
    ("upscaler_mode", Width::U8),
    ("upscaler_scale", Width::F32),
    ("max_step", Width::F32),
];

/// How a template value is written (little-endian).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Width {
    U8,
    U32,
    F32,
}

impl Width {
    fn len(self) -> usize {
        match self {
            Width::U8 => 1,
            Width::U32 | Width::F32 => 4,
        }
    }

    fn word(self) -> &'static str {
        match self {
            Width::U8 => "u8",
            Width::U32 => "u32",
            Width::F32 => "f32",
        }
    }
}

/// One byte of a patch's template: kept as it is, written, or part of a
/// value the engine fills in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Piece {
    Keep,
    Byte(u8),
    Value(&'static str, Width),
}

/// What must be at a site before it is patched.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Stock {
    /// The BLAKE3 hash of the bytes.
    Hash([u8; 32]),
    /// The bytes themselves.
    Exact(Vec<u8>),
}

/// A site of a patch group: what must be at `offset` of the executable's
/// image (`stock_len` bytes) and the template written there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Patch {
    pub offset: u64,
    pub stock_len: usize,
    pub stock: Stock,
    pub replace: Vec<Piece>,
}

/// The engine's values for a group's templates ([`VALUES`]).
#[derive(Clone, Debug, Default)]
pub struct Values(HashMap<&'static str, Vec<u8>>);

impl Values {
    fn known(name: &str, width: Width) -> &'static str {
        let (known, w) = VALUES.iter().find(|(n, _)| *n == name).copied().unwrap_or_else(|| panic!("{name} is not a template value"));
        assert_eq!(w, width, "{name} is written as {}", w.word());
        known
    }

    pub fn u32(mut self, name: &str, v: u32) -> Self {
        self.0.insert(Self::known(name, Width::U32), v.to_le_bytes().to_vec());
        self
    }

    pub fn f32(mut self, name: &str, v: f32) -> Self {
        self.0.insert(Self::known(name, Width::F32), v.to_le_bytes().to_vec());
        self
    }

    pub fn u8(mut self, name: &str, v: u8) -> Self {
        self.0.insert(Self::known(name, Width::U8), vec![v]);
        self
    }
}

/// Parses a template: hex bytes, `..` for a byte kept, `{name:width}` for a
/// value of [`VALUES`]; spaces are ignored. `Err` names what is wrong.
fn template(text: &str) -> Result<Vec<Piece>, String> {
    let text: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    let mut pieces = Vec::new();
    let mut rest = text.as_str();
    while !rest.is_empty() {
        if let Some(after) = rest.strip_prefix("..") {
            pieces.push(Piece::Keep);
            rest = after;
        } else if let Some(after) = rest.strip_prefix('{') {
            let end = after.find('}').ok_or("an unclosed {")?;
            let (name, width) = after[..end].split_once(':').ok_or("a value without its width")?;
            let (known, w) = VALUES.iter().find(|(n, _)| *n == name).copied().ok_or_else(|| format!("the value {name} is not one the engine fills in"))?;
            if w.word() != width {
                return Err(format!("the value {name} is written as {}, not {width}", w.word()));
            }
            pieces.extend(std::iter::repeat_n(Piece::Value(known, w), w.len()));
            rest = &after[end + 1..];
        } else {
            let byte = rest.get(..2).and_then(|b| u8::from_str_radix(b, 16).ok()).ok_or("not hex bytes")?;
            pieces.push(Piece::Byte(byte));
            rest = &rest[2..];
        }
    }
    if pieces.is_empty() { Err("empty".into()) } else { Ok(pieces) }
}

/// Why a profile, a group or a table was not used.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refused {
    /// The file could not be read or parsed.
    Unreadable(String),
    /// A format this engine does not read.
    Format(u32),
    /// For another executable: the profile's hash and the executable's.
    Image { profile: String, executable: String },
    /// An entry is malformed: which, and why.
    Entry(String),
    /// A group's site whose stock bytes differ (or cannot be read): the
    /// group and the site's offset.
    Stock { group: String, offset: u64 },
    /// No such group, or table.
    Missing(String),
    /// A group whose template asks for a value the engine did not give: the
    /// group and the value.
    Value { group: String, value: String },
    /// A table's file is not there, or its hash differs.
    Table(String),
    /// The install was refused: the profile names no shader for these roles
    /// the engine reads at run time ([`REFUSE_EMPTY_ROLES`]), each with what
    /// it is for (`--allow-empty-roles` installs it anyway). `reported` are
    /// the empty roles of [`REPORT_ONLY_ROLES`], said but not refused.
    EmptyRoles {
        refused: Vec<(&'static str, &'static str)>,
        reported: Vec<(&'static str, &'static str)>,
    },
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Refused::Unreadable(why) => write!(f, "the title profile could not be read: {why}"),
            Refused::Format(n) => write!(f, "the title profile is of format {n}; this engine reads {FORMAT}"),
            Refused::Image { profile, executable } => {
                write!(f, "the title profile is for the executable {profile}, not for this one ({executable})")
            }
            Refused::Entry(why) => write!(f, "a title profile entry is malformed: {why}"),
            Refused::Stock { group, offset } => {
                write!(f, "the patch group {group} does not match this executable at {offset:#x}: not applied")
            }
            Refused::Missing(what) => write!(f, "the title profile has no {what}"),
            Refused::Value { group, value } => write!(f, "the patch group {group} needs the value {value}, which this run has not: not applied"),
            Refused::Table(why) => write!(f, "a title profile table was refused: {why}"),
            Refused::EmptyRoles { refused, .. } => {
                let names: Vec<&str> = refused.iter().map(|(role, _)| *role).collect();
                write!(
                    f,
                    "the title profile names no shader for the roles the engine reads at run time: {} (--allow-empty-roles installs it anyway)",
                    names.join(", ")
                )
            }
        }
    }
}

/// A profile as read: the executable it is for, its patch groups, its
/// shaders by role, and its tables (name, file, hash; each file's path is
/// the directory it was read from joined with the name).
#[derive(Debug, Default)]
pub struct Profile {
    image: [u8; 32],
    groups: HashMap<String, Vec<Patch>>,
    /// Groups refused when read, and why.
    refused: HashMap<String, String>,
    places: HashMap<String, u64>,
    shaders: HashMap<String, Vec<ShaderId>>,
    code: HashMap<(String, ShaderId), Vec<CodePatch>>,
    /// Each table's file name (as the profile writes it) and hash.
    tables: HashMap<String, (String, [u8; 32])>,
    /// Where table files are looked for: the profile's own folder first,
    /// then the other places a profile is looked for ([`places`]).
    table_dirs: Vec<PathBuf>,
    /// The file the profile was read from (empty when parsed from text).
    file: PathBuf,
    /// The BLAKE3 hash of the profile's text.
    digest: [u8; 32],
    /// For another executable than the one it runs with: its shaders' roles
    /// and tables are used, its patch groups and places are not.
    exe_differs: bool,
}

/// Whether a profile for another executable is used for its shaders' roles
/// and tables (`VICTORY_PROFILE_ANY_EXE`, on; `0`, `off`, `false` or `no`, in
/// any case: refused whole, as before).
fn any_exe() -> bool {
    any_exe_from(std::env::var_os("VICTORY_PROFILE_ANY_EXE").map(|v| v.to_string_lossy().into_owned()).as_deref())
}

/// Whether the value of `VICTORY_PROFILE_ANY_EXE` (none when unset) lets a
/// profile for another executable be used: `0`, `off`, `false` and `no` say
/// no, in any case; anything else, and nothing at all, says yes.
fn any_exe_from(value: Option<&str>) -> bool {
    !value.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"))
}

// Only the format number, read before the rest (a newer format may have keys
// this one refuses).
#[derive(serde::Deserialize)]
struct FormatOnly {
    format: u32,
}

// The file as written (`docs/title-profile-format.md`).
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    // (Checked through `FormatOnly` before; named here so that the key is
    // not refused as unknown.)
    #[serde(rename = "format")]
    _format: u32,
    image: ImageEntry,
    #[serde(default)]
    patch: Vec<PatchEntry>,
    #[serde(default)]
    shader: Vec<ShaderEntry>,
    #[serde(default)]
    table: Vec<TableEntry>,
    #[serde(default)]
    code_patch: Vec<CodePatchEntry>,
    #[serde(default)]
    place: Vec<PlaceEntry>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct PlaceEntry {
    name: String,
    #[serde(default)]
    offset: Option<u64>,
    #[serde(default)]
    value: Option<u64>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct CodePatchEntry {
    role: String,
    #[serde(default)]
    hash: Option<String>,
    #[serde(default)]
    digest: Option<String>,
    offset: u32,
    expect: String,
    replace: String,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ImageEntry {
    blake3: String,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct PatchEntry {
    group: String,
    offset: u64,
    #[serde(default)]
    stock_len: Option<usize>,
    #[serde(default)]
    stock_blake3: Option<String>,
    #[serde(default)]
    stock: Option<String>,
    replace: String,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ShaderEntry {
    role: String,
    #[serde(default)]
    hash: Option<String>,
    #[serde(default)]
    digest: Option<String>,
    #[serde(default)]
    name_len: Option<u32>,
    #[serde(default)]
    name_fnv: Option<String>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct TableEntry {
    name: String,
    file: String,
    blake3: String,
}

/// The FNV-1a 64 of the empty name: a `name_len` of 0 with it would match
/// every `CS_` program of a container, so no entry may carry it.
const EMPTY_NAME_FNV: u64 = 0xcbf2_9ce4_8422_2325;

/// A shader's identity from an entry: exactly one of a 16-hex `hash`, a
/// 32-hex `digest`, or `name_len` with a 16-hex `name_fnv`.
fn shader_id(role: &str, hash: Option<&str>, digest: Option<&str>, name_len: Option<u32>, name_fnv: Option<&str>) -> Result<ShaderId, Refused> {
    let bad = |what: &str| Refused::Entry(format!("shader of role {role}: {what}"));
    match (hash, digest, name_len, name_fnv) {
        (Some(h), None, None, None) => {
            let h = h.trim();
            if h.len() != 16 {
                return Err(bad("hash is not 16 hex digits"));
            }
            Ok(ShaderId::Hash(u64::from_str_radix(h, 16).map_err(|_| bad("hash"))?))
        }
        (None, Some(d), None, None) => {
            let d = hex(d).and_then(|b| <[u8; 16]>::try_from(b).ok()).ok_or_else(|| bad("digest is not 32 hex digits"))?;
            Ok(ShaderId::Digest(d))
        }
        (None, None, Some(len), Some(fnv)) => {
            let fnv = fnv.trim();
            if fnv.len() != 16 {
                return Err(bad("name_fnv is not 16 hex digits"));
            }
            // A name of three bytes is the `CS_` prefix itself, and shorter
            // ones are prefixes of it: each would match the prefix at every
            // position of every program, so the role would name every program.
            if len <= 3 {
                return Err(bad("name_len is 3 or less: such a name matches the CS_ prefix of every program"));
            }
            let fnv = u64::from_str_radix(fnv, 16).map_err(|_| bad("name_fnv"))?;
            if fnv == EMPTY_NAME_FNV {
                return Err(bad("name_fnv is the hash of the empty name"));
            }
            Ok(ShaderId::Name { len, fnv })
        }
        _ => Err(bad("give one of hash, digest, or name_len with name_fnv")),
    }
}

/// Hex digits to bytes; `None` for an odd length or a non-hex digit.
fn hex(text: &str) -> Option<Vec<u8>> {
    let text = text.trim();
    if !text.len().is_multiple_of(2) {
        return None;
    }
    (0..text.len()).step_by(2).map(|i| u8::from_str_radix(text.get(i..i + 2)?, 16).ok()).collect()
}

/// A 32-byte hash written in hex.
fn hash32(text: &str, what: &str) -> Result<[u8; 32], Refused> {
    hex(text).and_then(|b| <[u8; 32]>::try_from(b).ok()).ok_or_else(|| Refused::Entry(format!("{what}: not 64 hex digits")))
}

/// A hash written in hex, for the lines.
pub fn hex_of(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

impl Profile {
    /// Reads a profile from `text`, for the executable whose file hashes to
    /// `executable`; its tables are looked for in `dir`. One for another
    /// executable is refused ([`Refused::Image`]).
    pub fn parse(text: &str, dir: &Path, executable: &[u8; 32]) -> Result<Profile, Refused> {
        Self::parse_with(text, dir, executable, false)
    }

    /// As [`Profile::parse`]; with `any_exe`, one for another executable is
    /// read too, without its patch groups and places ([`Profile::exe_differs`]).
    pub fn parse_with(text: &str, dir: &Path, executable: &[u8; 32], any_exe: bool) -> Result<Profile, Refused> {
        let format: FormatOnly = toml::from_str(text).map_err(|e| Refused::Unreadable(e.to_string()))?;
        if format.format != FORMAT {
            return Err(Refused::Format(format.format));
        }
        let file: File = toml::from_str(text).map_err(|e| Refused::Unreadable(e.to_string()))?;
        let image = hash32(&file.image.blake3, "image")?;
        let exe_differs = &image != executable;
        if exe_differs && !any_exe {
            return Err(Refused::Image { profile: hex_of(&image), executable: hex_of(executable) });
        }
        let mut profile = Profile {
            image,
            table_dirs: vec![dir.to_path_buf()],
            digest: *blake3::hash(text.as_bytes()).as_bytes(),
            exe_differs,
            ..Profile::default()
        };
        for p in file.patch {
            let what = format!("patch {} at {:#x}", p.group, p.offset);
            let replace = match template(&p.replace) {
                Ok(replace) => replace,
                // A value the engine does not fill in refuses the group, not
                // the profile (a newer engine's group in an older one).
                Err(why) if why.contains("not one the engine fills in") => {
                    tracing::warn!(group = %p.group, why = %why, "a title profile patch group asks for a value this engine does not fill in: the group is refused");
                    profile.refused.insert(p.group.clone(), why);
                    continue;
                }
                Err(why) => return Err(Refused::Entry(format!("{what}: replace: {why}"))),
            };
            let (stock, stock_len) = match (&p.stock_blake3, &p.stock) {
                (Some(h), None) => (Stock::Hash(hash32(h, &what)?), p.stock_len.unwrap_or(replace.len())),
                (None, Some(x)) => {
                    let bytes = hex(x).filter(|b| !b.is_empty()).ok_or_else(|| Refused::Entry(format!("{what}: stock is not hex bytes")))?;
                    if p.stock_len.is_some_and(|n| n != bytes.len()) {
                        return Err(Refused::Entry(format!("{what}: stock_len is not the length of stock")));
                    }
                    let n = bytes.len();
                    (Stock::Exact(bytes), n)
                }
                _ => return Err(Refused::Entry(format!("{what}: give stock_blake3 or stock, one of them"))),
            };
            if stock_len < replace.len() {
                return Err(Refused::Entry(format!("{what}: the template is longer than the stock bytes checked")));
            }
            profile.groups.entry(p.group).or_default().push(Patch { offset: p.offset, stock_len, stock, replace });
        }
        for g in profile.refused.keys() {
            profile.groups.remove(g);
        }
        for pl in file.place {
            let at = match (pl.offset, pl.value) {
                (Some(v), None) | (None, Some(v)) => v,
                _ => return Err(Refused::Entry(format!("place {}: give offset or value, one of them", pl.name))),
            };
            profile.places.insert(pl.name, at);
        }
        // No two sites may touch the same bytes, in one group or in two.
        let mut sites: Vec<(u64, u64, &str)> =
            profile.groups.iter().flat_map(|(g, ps)| ps.iter().map(move |p| (p.offset, p.offset + p.stock_len as u64, g.as_str()))).collect();
        sites.sort_unstable();
        if let Some(w) = sites.windows(2).find(|w| w[1].0 < w[0].1) {
            return Err(Refused::Entry(format!("patch sites at {:#x} ({}) and {:#x} ({}) overlap", w[0].0, w[0].2, w[1].0, w[1].2)));
        }
        for s in file.shader {
            if !known_role(&s.role) {
                tracing::warn!(role = %s.role, "a title profile shader's role is not one this engine knows: left out");
                continue;
            }
            let id = shader_id(&s.role, s.hash.as_deref(), s.digest.as_deref(), s.name_len, s.name_fnv.as_deref())?;
            if !kind_fits(&s.role, id) {
                tracing::warn!(role = %s.role, given = kind_word(id), "a title profile shader is told in a way its role is never matched by: left out");
                continue;
            }
            profile.shaders.entry(s.role).or_default().push(id);
        }
        for c in file.code_patch {
            if !known_role(&c.role) {
                tracing::warn!(role = %c.role, "a title profile code patch's role is not one this engine knows: left out");
                continue;
            }
            if c.hash.is_some() {
                // The translator has only the container's digest at hand.
                tracing::warn!(role = %c.role, offset = c.offset, "a title profile code patch is given by hash: code patches are matched by digest, so it is never applied");
            }
            let id = shader_id(&c.role, c.hash.as_deref(), c.digest.as_deref(), None, None)?;
            let (Some(expect), Some(replace)) = (hex(&c.expect), hex(&c.replace)) else {
                return Err(Refused::Entry(format!("code patch of role {} at {:#x}: expect and replace must be hex", c.role, c.offset)));
            };
            if expect.len() != replace.len() || expect.is_empty() {
                return Err(Refused::Entry(format!("code patch of role {} at {:#x}: expect and replace differ in length", c.role, c.offset)));
            }
            profile.code.entry((c.role, id)).or_default().push(CodePatch { offset: c.offset, expect, replace });
        }
        for t in file.table {
            let plain = Path::new(&t.file).file_name().is_some_and(|n| n == std::ffi::OsStr::new(&t.file));
            if !plain || t.file.contains([':', '/', '\\']) || t.file.contains("..") {
                return Err(Refused::Entry(format!("table {}: its file must lie beside the profile", t.name)));
            }
            let hash = hash32(&t.blake3, &format!("table {}", t.name))?;
            profile.tables.insert(t.name, (t.file, hash));
        }
        if exe_differs {
            // Sites and places are offsets of the executable the profile is
            // for: in another one they could be anything.
            profile.groups.clear();
            profile.refused.clear();
            profile.places.clear();
        }
        Ok(profile)
    }

    /// The executable this profile is for.
    pub fn image(&self) -> &[u8; 32] {
        &self.image
    }

    /// Whether the profile is for another executable than the one it was
    /// read for (read with `any_exe`): its patch groups and places are left out.
    pub fn exe_differs(&self) -> bool {
        self.exe_differs
    }

    /// The file it was read from (empty when parsed from text).
    pub fn file(&self) -> &Path {
        &self.file
    }

    /// The BLAKE3 hash of the profile's text.
    pub fn digest(&self) -> &[u8; 32] {
        &self.digest
    }

    /// The patch groups that can be applied (sorted).
    pub fn group_names(&self) -> Vec<&str> {
        let mut names: Vec<&str> = self.groups.keys().map(String::as_str).collect();
        names.sort_unstable();
        names
    }

    /// The groups refused when read, and why.
    pub fn refused_groups(&self) -> impl Iterator<Item = (&str, &str)> {
        self.refused.iter().map(|(g, why)| (g.as_str(), why.as_str()))
    }

    /// The tables' names (sorted).
    pub fn table_names(&self) -> Vec<&str> {
        let mut names: Vec<&str> = self.tables.keys().map(String::as_str).collect();
        names.sort_unstable();
        names
    }

    /// Table `name`'s file name and hash, as the profile gives them.
    pub fn table_entry(&self, name: &str) -> Option<(&str, &[u8; 32])> {
        self.tables.get(name).map(|(file, hash)| (file.as_str(), hash))
    }

    /// How many shaders the profile names, over all roles.
    pub fn shader_count(&self) -> usize {
        self.shaders.values().map(Vec::len).sum()
    }

    /// Each role it names shaders for, with how many (sorted by role).
    pub fn role_counts(&self) -> Vec<(&str, usize)> {
        let mut out: Vec<(&str, usize)> = self.shaders.iter().map(|(r, ids)| (r.as_str(), ids.len())).collect();
        out.sort_unstable();
        out
    }

    /// The shaders that play `role` (none if the profile names none).
    pub fn shaders(&self, role: &str) -> &[ShaderId] {
        self.shaders.get(role).map_or(&[], Vec::as_slice)
    }

    /// Every role the profile names shaders for.
    pub fn roles(&self) -> impl Iterator<Item = &str> {
        self.shaders.keys().map(String::as_str)
    }

    /// Whether shader `id` plays `role`.
    pub fn plays(&self, id: ShaderId, role: &str) -> bool {
        self.shaders(role).contains(&id)
    }

    /// The patches of shader `id`'s code for `role` (none if the profile has
    /// none).
    pub fn code_patches(&self, role: &str, id: ShaderId) -> &[CodePatch] {
        self.code.get(&(role.to_string(), id)).map_or(&[], Vec::as_slice)
    }

    /// A digest of what in the profile decides how shaders are translated
    /// (the shaders of [`TRANSLATOR_ROLES`] and every code patch), for the
    /// shader cache's key: a profile that changes a translation makes the
    /// cached one stale, one that changes only other roles does not. Bytes
    /// written explicitly (a tag a kind of entry, fixed widths, lengths in
    /// front of strings and byte runs), with the format number first.
    pub fn translation_key(&self) -> [u8; 32] {
        fn id_bytes(id: &ShaderId) -> Vec<u8> {
            match *id {
                ShaderId::Hash(h) => [&[1u8][..], &h.to_le_bytes()].concat(),
                ShaderId::Digest(d) => [&[2u8][..], &d].concat(),
                ShaderId::Name { len, fnv } => [&[3u8][..], &len.to_le_bytes(), &fnv.to_le_bytes()].concat(),
            }
        }
        fn run(h: &mut blake3::Hasher, bytes: &[u8]) {
            h.update(&(bytes.len() as u64).to_le_bytes());
            h.update(bytes);
        }
        let mut h = blake3::Hasher::new();
        h.update(&FORMAT.to_le_bytes());
        for &role in TRANSLATOR_ROLES {
            let mut ids: Vec<Vec<u8>> = self.shaders(role).iter().map(id_bytes).collect();
            ids.sort();
            h.update(b"S");
            run(&mut h, role.as_bytes());
            h.update(&(ids.len() as u64).to_le_bytes());
            for id in ids {
                h.update(&id);
            }
        }
        let mut code: Vec<(&String, Vec<u8>, &Vec<CodePatch>)> =
            self.code.iter().map(|((role, id), patches)| (role, id_bytes(id), patches)).collect();
        code.sort_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
        for (role, id, patches) in code {
            h.update(b"C");
            run(&mut h, role.as_bytes());
            h.update(&id);
            h.update(&(patches.len() as u64).to_le_bytes());
            for p in patches {
                h.update(&p.offset.to_le_bytes());
                run(&mut h, &p.expect);
                run(&mut h, &p.replace);
            }
        }
        *h.finalize().as_bytes()
    }

    /// The roles under family `family` (`"pass."`) and their shaders.
    pub fn family<'a>(&'a self, family: &'a str) -> impl Iterator<Item = (&'a str, &'a [ShaderId])> + 'a {
        self.shaders.iter().filter(move |(role, _)| role.starts_with(family)).map(|(role, ids)| (role.as_str(), ids.as_slice()))
    }

    /// Patch group `group`'s sites, as read.
    pub fn group(&self, group: &str) -> Result<&[Patch], Refused> {
        if let Some(why) = self.refused.get(group) {
            return Err(Refused::Entry(format!("patch group {group}: {why}")));
        }
        self.groups.get(group).map(Vec::as_slice).ok_or_else(|| Refused::Missing(format!("patch group {group}")))
    }

    /// The bytes to write for patch group `group` with `values`, as runs
    /// (offset, bytes), if every site's stock bytes are there: `read` gives
    /// the `len` bytes of the image at an offset (`None` if they cannot be
    /// read). All or nothing: one site that differs, or one value not
    /// given, refuses the group, and nothing of it is to be written.
    pub fn writes(&self, group: &str, values: &Values, read: impl Fn(u64, usize) -> Option<Vec<u8>>) -> Result<Vec<(u64, Vec<u8>)>, Refused> {
        let sites = self.group(group)?;
        for site in sites {
            let there = read(site.offset, site.stock_len);
            let same = there.is_some_and(|bytes| match &site.stock {
                Stock::Hash(h) => blake3::hash(&bytes).as_bytes() == h,
                Stock::Exact(x) => &bytes == x,
            });
            if !same {
                return Err(Refused::Stock { group: group.to_string(), offset: site.offset });
            }
        }
        let mut runs = Vec::new();
        for site in sites {
            let mut run: Option<(u64, Vec<u8>)> = None;
            let mut i = 0;
            while i < site.replace.len() {
                let at = site.offset + i as u64;
                let bytes: Vec<u8> = match &site.replace[i] {
                    Piece::Keep => {
                        runs.extend(run.take());
                        i += 1;
                        continue;
                    }
                    Piece::Byte(b) => vec![*b],
                    Piece::Value(name, width) => {
                        let v = values.0.get(name).ok_or_else(|| Refused::Value { group: group.to_string(), value: (*name).to_string() })?;
                        debug_assert_eq!(v.len(), width.len());
                        v.clone()
                    }
                };
                match &mut run {
                    Some((_, r)) => r.extend_from_slice(&bytes),
                    None => run = Some((at, bytes.clone())),
                }
                i += bytes.len();
            }
            runs.extend(run);
        }
        Ok(runs)
    }

    /// Place `name` ([[place]]): an offset of the executable's image, or a
    /// number, read while running, never written.
    pub fn place(&self, name: &str) -> Option<u64> {
        self.places.get(name).copied()
    }

    /// Place `name` ([[place]]), if `len` bytes read there lie inside an image
    /// of `size` bytes: `offset.checked_add(len) <= size`. A garbled place is
    /// then never read past the image, where the arithmetic of a release build
    /// would wrap and pass a plain `offset + len > size` check. Diagnostic
    /// readers that walk the image (the timers, the settings object) ask this.
    pub fn place_within(&self, name: &str, len: u64, size: u64) -> Option<u64> {
        let at = self.place(name)?;
        at.checked_add(len).filter(|&end| end <= size).map(|_| at)
    }

    /// Whether the profile has patch group `group` (checked or not).
    pub fn has_group(&self, group: &str) -> bool {
        self.groups.contains_key(group)
    }

    /// Table `name`'s bytes, if its file is there and hashes as the profile
    /// says. Looked for beside the profile first, then in the other places a
    /// profile is looked for; under its own name or a renamed copy of it (a
    /// browser's `bcpack-tables (1).bin`), which the hash tells apart.
    pub fn table(&self, name: &str) -> Result<Vec<u8>, Refused> {
        let (path, len) = self.table_place_of(name)?;
        read_table(&path, len).map_err(|why| Refused::Table(format!("{name}: {why}")))
    }

    /// Table `name`'s bytes, refusing a file whose size is not `size` before
    /// it is read: a table kind has one size (the BCPack table file's
    /// `TABLES_SIZE`), so a file of another size is damaged or not one, and
    /// reading it whole to find that out is what an oversized stray file
    /// costs.
    pub fn table_exact(&self, name: &str, size: u64) -> Result<Vec<u8>, Refused> {
        let (path, len) = self.table_place_of(name)?;
        if len != size {
            return Err(Refused::Table(format!(
                "{name}: {} is {len} bytes where a table file of this kind is {size}",
                path.display()
            )));
        }
        read_table(&path, len).map_err(|why| Refused::Table(format!("{name}: {why}")))
    }

    /// Where table `name`'s file was found ([`Profile::table`]). The file is
    /// read to check its hash (streamed, not held whole) and its size comes
    /// from the metadata; only the path is handed back.
    pub fn table_path(&self, name: &str) -> Option<PathBuf> {
        self.table_place_of(name).ok().map(|(path, _)| path)
    }

    /// Table `name`'s file found and hashed, its path and size: what its
    /// readers need before any of its bytes are read.
    fn table_place_of(&self, name: &str) -> Result<(PathBuf, u64), Refused> {
        let (file, hash) = self.tables.get(name).ok_or_else(|| Refused::Missing(format!("table {name}")))?;
        table_place(&self.table_dirs, file, hash).map_err(|why| Refused::Table(format!("{name}: {why}")))
    }
}

/// Whether the profile names a shader for `role` ([`LOAD_BEARING_ROLES`]
/// entries: a role, or a family, counting once).
fn names_role(profile: &Profile, role: &str) -> bool {
    profile.shaders.keys().any(|named| plays_known(role, named))
}

/// The roles of [`LOAD_BEARING_ROLES`] (both lists) the profile names no
/// shader for, with what each is for: what a run says at info, and what an
/// install says before it goes on or stops.
pub fn empty_load_bearing(profile: &Profile) -> Vec<(&'static str, &'static str)> {
    LOAD_BEARING_ROLES.iter().copied().filter(|&(role, _)| !names_role(profile, role)).collect()
}

/// The roles of [`REFUSE_EMPTY_ROLES`] the profile names no shader for, with
/// what each costs: an install refuses on these ([`Refused::EmptyRoles`])
/// unless `--allow-empty-roles` is given.
pub fn empty_refuse_roles(profile: &Profile) -> Vec<(&'static str, &'static str)> {
    REFUSE_EMPTY_ROLES.iter().copied().filter(|&(role, _)| !names_role(profile, role)).collect()
}

/// The roles of [`REPORT_ONLY_ROLES`] the profile names no shader for, with
/// what each costs: an install and a run name these and go on.
pub fn empty_report_only_roles(profile: &Profile) -> Vec<(&'static str, &'static str)> {
    REPORT_ONLY_ROLES.iter().copied().filter(|&(role, _)| !names_role(profile, role)).collect()
}

/// How many of [`LOAD_BEARING_ROLES`] the profile names shaders for.
pub fn named_load_bearing(profile: &Profile) -> usize {
    LOAD_BEARING_ROLES.len() - empty_load_bearing(profile).len()
}

/// The largest a table file may be, in bytes (256 MiB): the title's own
/// `pipelines` list takes about 50 MB, so a file much bigger than this is not
/// this title's table. The size is read from the file's metadata before the
/// file is read, so a stray multi-GB `bcpack*.bin` beside the executable (or
/// an oversized `pipelines` table) is refused instead of allocated at start.
pub const MAX_TABLE_SIZE: u64 = 256 << 20;

/// A file's size, `None` if it is not there; a folder or anything else that
/// is not a plain file is refused, and so is one over [`MAX_TABLE_SIZE`]. All
/// of it comes from the metadata: no table file is opened to find out.
fn table_size(path: &Path) -> Result<Option<u64>, String> {
    let meta = match std::fs::metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.to_string()),
    };
    if !meta.is_file() {
        return Err(format!("{} is not a plain file", path.display()));
    }
    let len = meta.len();
    if len > MAX_TABLE_SIZE {
        return Err(format!("{} is {len} bytes, more than the {MAX_TABLE_SIZE} a table file may be", path.display()));
    }
    Ok(Some(len))
}

/// A file's BLAKE3 hash, read in chunks (a table file may be tens of MB and
/// is not read whole just to be checked).
fn hash_of(path: &Path) -> Result<[u8; 32], String> {
    let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut hasher = blake3::Hasher::new();
    hasher.update_reader(file).map_err(|e| e.to_string())?;
    Ok(*hasher.finalize().as_bytes())
}

/// One word for why a table was refused, for the launcher's line
/// (`tables=missing:pipelines(over-cap)`): the messages [`table_size`],
/// [`hash_of`] and [`table_place`] give are what it reads. `None` for a file
/// that is simply not there.
fn why_word(why: &str) -> Option<&'static str> {
    if why.contains("more than the") {
        Some("over-cap")
    } else if why.contains("is not a plain file") {
        Some("not-a-file")
    } else if why.contains("does not hash") {
        Some("differs")
    } else if why.contains("is not beside the profile") || why.contains("is not there") {
        None
    } else {
        Some("unreadable")
    }
}

/// Whether `path` is the table whose hash is `hash`: its size from the
/// metadata first (a file over [`MAX_TABLE_SIZE`] is refused before it is
/// read), then its hash streamed. `None` if it is not: the reason it was
/// passed by is kept in `passed_by` (a folder under the name, a file over
/// the cap, one that cannot be read), a file that hashes otherwise in
/// `differs`. One bad candidate is not the end of the search.
fn look(
    path: PathBuf,
    hash: &[u8; 32],
    differs: &mut Option<PathBuf>,
    passed_by: &mut Option<(PathBuf, String)>,
) -> Option<(PathBuf, u64)> {
    match table_size(&path) {
        Ok(Some(len)) => match hash_of(&path) {
            Ok(seen) if seen == *hash => return Some((path, len)),
            Ok(_) => {
                differs.get_or_insert(path);
            }
            Err(why) => {
                passed_by.get_or_insert((path, why));
            }
        },
        Ok(None) => {}
        Err(why) => {
            passed_by.get_or_insert((path, why));
        }
    }
    None
}

/// The first file in `dirs` that is `file` or a renamed copy of it (its stem
/// and extension, anything between: `name (1).bin`) and hashes to `hash`: its
/// path and the size its metadata gave (the hash is streamed, the file is not
/// read whole). A candidate that cannot be one (a folder under the name, a
/// file over the cap, one that cannot be read) is passed by and the search
/// goes on; if none is found, what was passed by is said.
fn table_place(dirs: &[PathBuf], file: &str, hash: &[u8; 32]) -> Result<(PathBuf, u64), String> {
    let lower = file.to_ascii_lowercase();
    let (stem, ext) = lower.rsplit_once('.').map_or((lower.as_str(), ""), |(s, e)| (s, e));
    let mut differs = None;
    let mut passed_by = None;
    for dir in dirs {
        if let Some(found) = look(dir.join(file), hash, &mut differs, &mut passed_by) {
            return Ok(found);
        }
        for path in files_in(dir) {
            let name = path.file_name().map(|n| n.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
            if name == lower || !name.starts_with(stem) || !name.ends_with(&format!(".{ext}")) {
                continue;
            }
            if let Some(found) = look(path, hash, &mut differs, &mut passed_by) {
                return Ok(found);
            }
        }
    }
    Err(match (differs, passed_by, dirs.first()) {
        (Some(path), _, _) => format!(
            "{} does not hash as the profile says: it is damaged or from another download (unpack the profile's archive again)",
            path.display()
        ),
        (None, Some((path, why)), _) => format!("{}: {why}", path.display()),
        (None, None, Some(dir)) => format!("the file {file} is not beside the profile ({}): keep the profile and {file} together", dir.display()),
        (None, None, None) => format!("the file {file} is not there"),
    })
}

/// A table file's bytes, read at most [`MAX_TABLE_SIZE`] of them: a file that
/// grew after its metadata was read (or a stream with no size) stops the read
/// at the cap instead of allocating what it claims.
fn read_table(path: &Path, len: u64) -> Result<Vec<u8>, String> {
    let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mut bytes = Vec::with_capacity(len.min(MAX_TABLE_SIZE) as usize);
    file.take(MAX_TABLE_SIZE + 1).read_to_end(&mut bytes).map_err(|e| e.to_string())?;
    if bytes.len() as u64 > MAX_TABLE_SIZE {
        return Err(format!("{} is more than the {MAX_TABLE_SIZE} bytes a table file may be", path.display()));
    }
    Ok(bytes)
}

/// The files (not folders) in `dir`, by name; none if it cannot be listed.
fn files_in(dir: &Path) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> =
        std::fs::read_dir(dir).map(|rd| rd.flatten().filter(|e| e.file_type().is_ok_and(|t| t.is_file())).map(|e| e.path()).collect()).unwrap_or_default();
    out.sort();
    out
}

/// The folders in `dir`, by name; none if it cannot be listed.
fn folders_in(dir: &Path) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> =
        std::fs::read_dir(dir).map(|rd| rd.flatten().filter(|e| e.file_type().is_ok_and(|t| t.is_dir())).map(|e| e.path()).collect()).unwrap_or_default();
    out.sort();
    out
}

/// Text of a profile file: UTF-8 (with or without a byte-order mark) or
/// UTF-16 with its mark (what some editors save).
fn read_text(path: &Path) -> std::io::Result<String> {
    let bytes = std::fs::read(path)?;
    decode_text(&bytes).ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidData, "not UTF-8 or UTF-16 text"))
}

fn decode_text(bytes: &[u8]) -> Option<String> {
    let utf16 = |rest: &[u8], word: fn([u8; 2]) -> u16| {
        let (words, tail) = rest.as_chunks::<2>();
        if !tail.is_empty() {
            return None;
        }
        String::from_utf16(&words.iter().map(|w| word(*w)).collect::<Vec<u16>>()).ok()
    };
    if let Some(rest) = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]) {
        String::from_utf8(rest.to_vec()).ok()
    } else if let Some(rest) = bytes.strip_prefix(&[0xff, 0xfe]) {
        utf16(rest, u16::from_le_bytes)
    } else if let Some(rest) = bytes.strip_prefix(&[0xfe, 0xff]) {
        utf16(rest, u16::from_be_bytes)
    } else {
        String::from_utf8(bytes.to_vec()).ok()
    }
}

/// The profile files in `dir`: `profile.toml` first, then other
/// `profile*.toml` (a browser's renamed copy, `profile (1).toml`), by name.
fn profile_files(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let exact = dir.join(FILE);
    if exact.is_file() {
        out.push(exact);
    }
    for path in files_in(dir) {
        let name = path.file_name().map(|n| n.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
        if name != FILE && name.starts_with("profile") && name.ends_with(".toml") {
            out.push(path);
        }
    }
    out
}

fn same_place(a: &Path, b: &Path) -> bool {
    a.as_os_str().eq_ignore_ascii_case(b.as_os_str())
}

/// The folder the player's installed profiles go to, for the executable
/// hashing to `executable` (`%LOCALAPPDATA%\foxhound\profiles\<hash>`).
pub fn installed_place(executable: &[u8; 32]) -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(|base| PathBuf::from(base).join("foxhound").join("profiles").join(hex_of(executable)))
}

/// Whether `path` is a folder an install is in the middle of:
/// `<name>.new-<pid>` (written, not swapped in yet) or `<name>.old-<pid>`
/// (the install being replaced), as [`beside`] names them. [`places`] walks
/// one level of the folders its roots hold, and `install_file` is public, so
/// an install into a folder beside the executable or the launcher would
/// otherwise put half a profile among the places looked in.
fn mid_install(path: &Path) -> bool {
    let Some(name) = path.file_name().map(|n| n.to_string_lossy().to_ascii_lowercase()) else { return false };
    [".new-", ".old-"].iter().any(|step| {
        name.rsplit_once(step).is_some_and(|(_, pid)| !pid.is_empty() && pid.bytes().all(|b| b.is_ascii_digit()))
    })
}

/// Where a profile for the executable hashing to `executable` is looked for,
/// in order:
/// 1. `VICTORY_TITLE_PROFILE_DIR`;
/// 2. the player's installed one ([`installed_place`], what "Load title
///    profile…" writes), so a profile installed on purpose wins over a stray
///    copy;
/// 3. the executable's folder `exe_dir`;
/// 4. this program's own folder (victory.exe's);
/// 5. the launcher's folder (`VICTORY_LAUNCHER_DIR`, which it passes);
/// 6. one level of folders inside 3-5 (a downloaded archive unpacked as it
///    is, `install\profile.toml`).
///
/// Table files (and the BCPack table file) are looked for in the same places.
/// With `VICTORY_TITLE_PROFILE=off` ([`turned_off`]), none.
pub fn places(exe_dir: Option<&Path>, executable: &[u8; 32]) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    if turned_off() {
        return out;
    }
    let mut push = |p: PathBuf| {
        if !p.as_os_str().is_empty() && !out.iter().any(|q| same_place(q, &p)) {
            out.push(p);
        }
    };
    if let Some(dir) = std::env::var_os("VICTORY_TITLE_PROFILE_DIR") {
        push(PathBuf::from(dir));
    }
    if let Some(dir) = installed_place(executable) {
        push(dir);
    }
    let own = std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf));
    let launcher = std::env::var_os("VICTORY_LAUNCHER_DIR").map(PathBuf::from);
    let roots: Vec<PathBuf> = [exe_dir.map(Path::to_path_buf), own, launcher].into_iter().flatten().collect();
    for root in &roots {
        push(root.clone());
    }
    for root in &roots {
        for sub in folders_in(root) {
            if !mid_install(&sub) {
                push(sub);
            }
        }
    }
    out
}

/// `VICTORY_TITLE_PROFILE=off`: no title profile and no table file is looked
/// for anywhere, as for a player who has none (to compare a start without
/// one while one is installed).
pub fn turned_off() -> bool {
    std::env::var("VICTORY_TITLE_PROFILE").is_ok_and(|v| v.trim().eq_ignore_ascii_case("off"))
}

/// What a search of [`places`] found.
#[derive(Debug, Default)]
struct Search {
    /// The profile used: the first for this executable, else (with
    /// `VICTORY_PROFILE_ANY_EXE` on) the first for another one.
    chosen: Option<Profile>,
    /// Other profiles there for this executable or another, not used.
    others: Vec<PathBuf>,
    /// Profile files there that could not be read or were refused, and why.
    refused: Vec<(PathBuf, String)>,
    /// The folders looked in.
    searched: Vec<PathBuf>,
}

fn search(exe_dir: Option<&Path>, executable: &[u8; 32]) -> Search {
    let lenient = any_exe();
    let searched = places(exe_dir, executable);
    let (mut same, mut differing, mut refused) = (Vec::new(), Vec::new(), Vec::new());
    for dir in &searched {
        for path in profile_files(dir) {
            let text = match read_text(&path) {
                Ok(text) => text,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => {
                    refused.push((path, format!("could not be read: {e}")));
                    continue;
                }
            };
            match Profile::parse_with(&text, dir, executable, lenient) {
                Ok(mut profile) => {
                    profile.file = path;
                    if profile.exe_differs { differing.push(profile) } else { same.push(profile) }
                }
                Err(e) => refused.push((path, e.to_string())),
            }
        }
    }
    let mut found = same.into_iter().chain(differing);
    let chosen = found.next().map(|mut p| {
        let own = p.table_dirs.clone();
        p.table_dirs = own.into_iter().chain(searched.iter().cloned()).collect();
        p
    });
    let others = found.map(|p| p.file).collect();
    Search { chosen, others, refused, searched }
}

fn listed(paths: &[PathBuf]) -> String {
    paths.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join("; ")
}

/// The profile among [`places`] for `executable` ([`places`]' order: the
/// first for it, else one for another executable without its patch groups).
/// Each profile passed by is said, and so is a search that finds none (with
/// every folder looked in).
pub fn find(exe_dir: Option<&Path>, executable: &[u8; 32]) -> Option<Profile> {
    let found = search(exe_dir, executable);
    for (path, why) in &found.refused {
        tracing::warn!(path = %path.display(), "a title profile is there but was passed by: {why}");
    }
    let Some(profile) = found.chosen else {
        tracing::warn!(
            executable = %hex_of(executable),
            searched = %listed(&found.searched),
            "no title profile for this executable: the engine runs without one"
        );
        return None;
    };
    tracing::info!(
        path = %profile.file.display(),
        groups = profile.groups.len(),
        shaders = profile.shader_count(),
        tables = profile.tables.len(),
        roles = profile.shaders.len(),
        profile_blake3 = %hex_of(&profile.digest),
        exe = if profile.exe_differs { "differs" } else { "same" },
        group_names = %profile.group_names().join(","),
        "a title profile is read"
    );
    tracing::info!(
        roles = %profile.role_counts().iter().map(|(r, n)| format!("{r}={n}")).collect::<Vec<_>>().join(","),
        "title profile: shaders per role"
    );
    // The roles an install would have refused: a run that was not installed
    // through this build still says which features it loses (once, here).
    let empty = empty_load_bearing(&profile);
    if !empty.is_empty() {
        tracing::info!(
            roles = %empty.iter().map(|(role, why)| format!("{role} ({why})")).collect::<Vec<_>>().join("; "),
            "the title profile names no shader for these roles the engine reads at run time: each is a feature off (docs/title-profile-format.md)"
        );
    }
    // The translator's stand-in for shadow rays, said once a run (a translation the shader cache
    // serves says nothing of it): the profile's shadow-ray programs answer "occluded" while the
    // structures are not built.
    let shadow_rays = profile.role_counts().iter().find(|(r, _)| *r == "shadow_rays").map_or(0, |(_, n)| *n);
    let set = |name: &str| std::env::var_os(name).is_some_and(|v| v == "1");
    if shadow_rays > 0 && !set("VICTORY_BVH_BUILDER") && !set("VICTORY_SHADOW_RAYS_LIT") {
        tracing::info!(
            programs = shadow_rays,
            "the title profile's shadow-ray programs answer every ray \"occluded\" while no ray-tracing structures are built (VICTORY_SHADOW_RAYS_LIT=1 tests them as other rays)"
        );
    }
    if profile.exe_differs {
        tracing::warn!(
            profile_for = %hex_of(&profile.image),
            executable = %hex_of(executable),
            "the title profile is for another copy of the executable: its shaders' roles and tables are used, its patch groups (output size, upscaler route, frame rate) are not"
        );
    }
    for (group, why) in profile.refused_groups() {
        tracing::warn!(group, "a title profile patch group is not used: {why}");
    }
    if !found.others.is_empty() {
        tracing::warn!(
            used = %profile.file.display(),
            also = %listed(&found.others),
            "more than one title profile was found: the first is used (remove the others to avoid confusion)"
        );
    }
    Some(profile)
}

static PROFILE: OnceLock<Option<Profile>> = OnceLock::new();

/// Sets the run's profile (once, at start, before the title runs).
pub fn install(profile: Option<Profile>) {
    let _ = PROFILE.set(profile);
}

/// What a found profile holds, for the launcher's line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Report {
    /// The file it was read from.
    pub file: PathBuf,
    /// The patch groups that can be applied.
    pub groups: Vec<String>,
    /// The tables it names.
    pub tables: Vec<String>,
    /// Tables whose file is not there, does not hash as said, is not a plain
    /// file or is over the cap: name, file, and one word for why when it is
    /// more than "not there" (`None`), for the launcher's line
    /// (`tables=missing:pipelines(over-cap)`).
    pub missing_tables: Vec<(String, String, Option<&'static str>)>,
    /// How many of the roles the engine reads at run time
    /// ([`LOAD_BEARING_ROLES`]) it names shaders for, and how many shaders in
    /// all.
    pub roles: usize,
    pub shaders: usize,
    /// For another copy of the executable (patch groups left out).
    pub exe_differs: bool,
    /// Other profiles found and not used.
    pub others: Vec<PathBuf>,
}

/// Whether a title profile is there for an executable (the launcher's line).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    /// One is used: what it holds.
    Loaded(Report),
    /// None is used; one there could not be read or was refused: where, and why.
    Refused(PathBuf, String),
    /// None: the folders looked in.
    NotLoaded(Vec<PathBuf>),
}

/// [`Status`] of the profiles among [`places`] for `executable`, as [`find`]
/// would take them; every table of the one used is checked.
pub fn status(exe_dir: Option<&Path>, executable: &[u8; 32]) -> Status {
    let found = search(exe_dir, executable);
    match found.chosen {
        Some(p) => {
            let missing_tables = p
                .table_names()
                .into_iter()
                .filter_map(|name| {
                    let file = p.tables[name].0.clone();
                    match p.table_place_of(name) {
                        Ok(_) => None,
                        Err(Refused::Missing(_)) => Some((name.to_string(), file, None)),
                        Err(why) => Some((name.to_string(), file, why_word(&why.to_string()))),
                    }
                })
                .collect();
            Status::Loaded(Report {
                file: p.file.clone(),
                groups: p.group_names().into_iter().map(str::to_string).collect(),
                tables: p.table_names().into_iter().map(str::to_string).collect(),
                missing_tables,
                roles: named_load_bearing(&p),
                shaders: p.shader_count(),
                exe_differs: p.exe_differs,
                others: found.others,
            })
        }
        None => match found.refused.into_iter().next() {
            Some((path, why)) => Status::Refused(path, why),
            None => Status::NotLoaded(found.searched),
        },
    }
}

/// Tables a profile is used without. The pipeline list only lets a first
/// start prepare the game's pipelines ahead: without it (missing, or a
/// damaged download) they are made while playing, as before it existed.
pub const OPTIONAL_TABLES: &[&str] = &["pipelines"];

/// Installs the profile at `chosen` (a profile file) for `executable`: it is
/// read and checked first (a malformed profile, a table file not beside it, or
/// a role of [`REFUSE_EMPTY_ROLES`] that the profile leaves empty is refused
/// and nothing is written; one for another copy of the executable only with
/// `VICTORY_PROFILE_ANY_EXE` on), then it and its table files are copied
/// into `into` ([`installed_place`]) under the names the profile gives,
/// whatever names they had. An [optional table](OPTIONAL_TABLES) whose file is
/// missing or does not hash is left out with a warning. The folder it went to.
///
/// The install swaps folders: everything is written to `<into>.new-<pid>`
/// beside the folder, the folder that was there is renamed to
/// `<into>.old-<pid>`, the new one renamed into its place, and the old one
/// deleted. A run that starts meanwhile reads the old install whole or the
/// new one whole, never one download's `profile.toml` beside another's
/// tables. There is a window between the two renames when `into` does not
/// exist: a run that looks in it finds no profile and runs without one (the
/// next start finds the new install). A failure before the swap removes
/// `<into>.new-<pid>` and leaves the install that was there. A failure of
/// the swap itself leaves the previous folder beside the target as
/// `<into>.old-<pid>` when it cannot be renamed back, and the next install
/// removes it.
pub fn install_file(chosen: &Path, executable: &[u8; 32], into: &Path) -> Result<PathBuf, Refused> {
    install_file_with(chosen, executable, into, false).map(|(path, _)| path)
}

/// [`install_file`], with `allow_empty_roles`: a profile that names no shader
/// for a role of [`REFUSE_EMPTY_ROLES`] is refused ([`Refused::EmptyRoles`]),
/// or with `allow_empty_roles` installed anyway, saying the empty roles of
/// both lists. Returns the folder it went to and those roles, each with what
/// it is for.
pub fn install_file_with(
    chosen: &Path,
    executable: &[u8; 32],
    into: &Path,
    allow_empty_roles: bool,
) -> Result<(PathBuf, Vec<(&'static str, &'static str)>), Refused> {
    install_file_then_with(chosen, executable, into, allow_empty_roles, |_, _| Ok(()))
}

/// [`install_file`], with `fill` called on the new folder (and the profile's
/// text) once the profile and its tables are written there and before the
/// swap: a process that installs a file the profile does not name (the
/// launcher's BCPack table file beside a profile that does not name one)
/// writes it there, so that the swap puts it in place with the rest. A
/// failure in `fill` removes the new folder and leaves the old install as it
/// was.
pub fn install_file_then(
    chosen: &Path,
    executable: &[u8; 32],
    into: &Path,
    fill: impl FnOnce(&Path, &str) -> Result<(), Refused>,
) -> Result<PathBuf, Refused> {
    install_file_then_with(chosen, executable, into, false, fill).map(|(path, _)| path)
}

/// [`install_file_then`], with `allow_empty_roles` (see [`install_file_with`]):
/// a profile that names no shader for a role of [`REFUSE_EMPTY_ROLES`] is
/// refused ([`Refused::EmptyRoles`]) before anything is written, or with
/// `allow_empty_roles` installed anyway and the empty roles of both lists
/// said. Returns the folder it went to and the empty roles.
pub fn install_file_then_with(
    chosen: &Path,
    executable: &[u8; 32],
    into: &Path,
    allow_empty_roles: bool,
    fill: impl FnOnce(&Path, &str) -> Result<(), Refused>,
) -> Result<(PathBuf, Vec<(&'static str, &'static str)>), Refused> {
    let text = read_text(chosen).map_err(|e| Refused::Unreadable(format!("{}: {e}", chosen.display())))?;
    let from = chosen.parent().unwrap_or(Path::new("."));
    let profile = Profile::parse_with(&text, from, executable, any_exe())?;
    // Every table is found and hashed (never read whole) before anything is
    // written: a profile that cannot be installed whole is refused with the
    // install that is there untouched. A broken table is said as a broken
    // table, not as an empty role.
    let mut tables = Vec::new();
    for name in profile.table_names() {
        match profile.table_place_of(name) {
            Ok((path, len)) => tables.push((profile.tables[name].0.clone(), profile.tables[name].1, path, len)),
            Err(why) if OPTIONAL_TABLES.contains(&name) => {
                tracing::warn!("{why}; the profile is installed without it");
                println!("title profile table left out: {why}");
            }
            Err(why) => return Err(why),
        }
    }
    // A role the engine reads at run time that the profile leaves empty is
    // said here rather than lost in a frame (the `face_shapes` lesson). The
    // refusal uses only `REFUSE_EMPTY_ROLES`: a report-only role is named
    // with its cost and the install goes on.
    let refused_roles = empty_refuse_roles(&profile);
    let reported_roles = empty_report_only_roles(&profile);
    if !refused_roles.is_empty() && !allow_empty_roles {
        return Err(Refused::EmptyRoles { refused: refused_roles, reported: reported_roles });
    }
    let empty: Vec<(&'static str, &'static str)> = refused_roles.into_iter().chain(reported_roles).collect();
    for (role, why) in &empty {
        tracing::warn!(role, why = *why, "the title profile leaves this role the engine reads at run time empty: its feature is off");
    }
    if into.exists() && !into.is_dir() {
        return Err(Refused::Unreadable(format!("{}: there is a file, not a folder, where the profile is installed", into.display())));
    }
    if let Some(parent) = into.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent).map_err(|e| Refused::Unreadable(format!("{}: {e}", parent.display())))?;
    }
    // Folders another process left beside the target (it was killed before
    // the swap, or between the two renames): dead weight, and this process's
    // own steps are not among them. One line per folder removed.
    for leftover in install_leftovers(into) {
        match std::fs::remove_dir_all(&leftover) {
            Ok(()) => tracing::info!(path = %leftover.display(), "a folder an earlier install left beside the profile was removed"),
            Err(e) => tracing::warn!(path = %leftover.display(), "a folder an earlier install left beside the profile could not be removed: {e}"),
        }
    }
    let staged = beside(into, "new");
    // A folder left by an install of this same process id that was killed
    // before the swap holds no profile.toml (it is written last), so it is
    // cleared rather than added to.
    let _ = std::fs::remove_dir_all(&staged);
    std::fs::create_dir(&staged).map_err(|e| Refused::Unreadable(format!("{}: {e}", staged.display())))?;
    let written = (|| -> Result<(), Refused> {
        for (file, expected, source, len) in &tables {
            // Copied by the OS, not held whole: the hash was checked when the
            // profile was, and the copy is what the profile names from now on.
            let staged_file = staged.join(file);
            std::fs::copy(source, &staged_file).map_err(|e| Refused::Table(format!("{file}: {e}")))?;
            let copied = std::fs::metadata(&staged_file).map_err(|e| Refused::Table(format!("{file}: {e}")))?;
            if copied.len() != *len {
                return Err(Refused::Table(format!("{file}: {} bytes were copied where the file had {len}", copied.len())));
            }
            // The hash was taken from the file before the copy: one of the
            // same size may have replaced it between then and now, so the
            // copy itself is hashed before it is installed. What is put in
            // place is what the profile names, not what was there a moment
            // ago.
            if hash_of(&staged_file).map_err(|why| Refused::Table(format!("{file}: {why}")))? != *expected {
                return Err(Refused::Table(format!(
                    "{file}: the copy does not hash as the profile says: the file changed while it was installed"
                )));
            }
        }
        // The profile.toml last: the new folder is not a profile until every
        // table is in it, which a reader looking into it would need.
        std::fs::write(staged.join(FILE), &text).map_err(|e| Refused::Unreadable(format!("{}: {e}", staged.display())))?;
        fill(&staged, &text)
    })();
    if let Err(e) = written {
        let _ = std::fs::remove_dir_all(&staged);
        return Err(e);
    }
    let previous = beside(into, "old");
    // An `.old-<pid>` from an install of this same process id that was killed
    // between the two renames is older than what is about to be installed.
    let _ = std::fs::remove_dir_all(&previous);
    let put_aside = into.exists();
    if put_aside
        && let Err(e) = std::fs::rename(into, &previous)
    {
        let _ = std::fs::remove_dir_all(&staged);
        return Err(Refused::Unreadable(format!("{}: {e}", into.display())));
    }
    if let Err(e) = std::fs::rename(&staged, into) {
        let _ = std::fs::remove_dir_all(&staged);
        if !put_aside {
            return Err(Refused::Unreadable(format!("{}: {e}", into.display())));
        }
        // The new folder could not be put in place and `into` is gone: the
        // previous install is renamed back, once and then once more, so that
        // the target is absent for as short a time as the swap needs. If it
        // cannot be, the error says where it is; a folder left beside the
        // target is not a profile (`mid_install`) and is cleared by the next
        // install.
        let mut back = std::fs::rename(&previous, into);
        if back.is_err() {
            back = std::fs::rename(&previous, into);
        }
        if let Err(back) = back {
            return Err(Refused::Unreadable(format!(
                "{}: {e}; the previous install could not be put back from {} ({back}): it is there, and the next install removes it",
                into.display(),
                previous.display()
            )));
        }
        return Err(Refused::Unreadable(format!("{}: {e}", into.display())));
    }
    if put_aside && let Err(e) = std::fs::remove_dir_all(&previous) {
        // The new install is in place and whole; an old folder beside it is
        // dead weight (no search names it) and is cleared by the next install.
        tracing::warn!(path = %previous.display(), "the previous install could not be removed: {e}");
    }
    Ok((into.to_path_buf(), empty))
}

/// A sibling of `into` for a step of the install: `<into>.new-<pid>` (the
/// profile being written) or `<into>.old-<pid>` (the one it replaces). A
/// sibling lies on the same volume, so renaming it into place does not copy
/// and cannot leave half a folder in the target — but the swap is two
/// renames, not one: between them `into` does not exist. Such a folder is
/// not a place a profile is looked for in ([`places`] names `into` exactly
/// and skips these names one level down, [`mid_install`]).
fn beside(into: &Path, what: &str) -> PathBuf {
    let mut name = into.as_os_str().to_os_string();
    name.push(format!(".{what}-{}", std::process::id()));
    PathBuf::from(name)
}

/// The `<into>.new-*` and `<into>.old-*` folders beside `into` that this
/// process is not using: what an install of another process left when it was
/// killed (before the swap, or between the two renames). Only siblings whose
/// name starts with the target's are listed; nothing else beside it is
/// touched.
fn install_leftovers(into: &Path) -> Vec<PathBuf> {
    let Some(parent) = into.parent() else { return Vec::new() };
    let Some(name) = into.file_name().map(|n| n.to_string_lossy().to_ascii_lowercase()) else { return Vec::new() };
    let prefix = format!("{name}.");
    let own = [format!(".new-{}", std::process::id()), format!(".old-{}", std::process::id())];
    let mut out: Vec<PathBuf> = std::fs::read_dir(parent)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .map(|e| e.path())
        .filter(|p| {
            let full = p.file_name().map(|n| n.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
            full.strip_prefix(&prefix).is_some_and(|rest| !own.iter().any(|o| o == rest)) && mid_install(p)
        })
        .collect();
    out.sort();
    out
}

/// The run's profile, if one was found.
pub fn get() -> Option<&'static Profile> {
    PROFILE.get().and_then(Option::as_ref)
}

/// The run's profile's [`Profile::translation_key`], or `None` without a
/// profile: the shader cache's key takes it in, so that translations made
/// under a profile are not served without it, and the other way round.
pub fn translation_key() -> Option<[u8; 32]> {
    get().map(Profile::translation_key)
}

/// The shaders of `role` in the run's profile (none without one).
pub fn shaders(role: &str) -> &'static [ShaderId] {
    get().map_or(&[], |p| p.shaders(role))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A made-up executable: some bytes the tests write themselves.
    fn image() -> (Vec<u8>, [u8; 32]) {
        let bytes: Vec<u8> = (0..4096u32).map(|i| (i * 7 + 3) as u8).collect();
        let hash = *blake3::hash(&bytes).as_bytes();
        (bytes, hash)
    }

    fn profile_text(image: &[u8; 32], stock_at_16: &[u8; 32], table_hash: &[u8; 32]) -> String {
        format!(
            r#"
format = 1
[image]
blake3 = "{}"
[[patch]]
group = "wide"
offset = 16
stock_blake3 = "{}"
replace = "90909090"
[[shader]]
role = "bake"
hash = "0123456789abcdef"
[[shader]]
role = "bake_geometry"
hash = "0123456789abcdee"
[[shader]]
role = "face_shapes"
hash = "0123456789abcded"
[[shader]]
role = "interface_composite"
hash = "0123456789abcdec"
[[shader]]
role = "scene_input"
hash = "0123456789abcdeb"
[[shader]]
role = "leave_out"
hash = "0123456789abcdea"
[[shader]]
role = "lds_unbounded"
hash = "0123456789abcde9"
[[shader]]
role = "water.leave_out"
hash = "0123456789abcde8"
[[shader]]
role = "rt_resolve"
name_len = 20
name_fnv = "68541240ea05c84a"
[[shader]]
role = "probe_ray_activation"
name_len = 28
name_fnv = "4a105f92c2a38ecc"
[[shader]]
role = "ambient.resolve"
name_len = 20
name_fnv = "1111111111111111"
[[shader]]
role = "ambient.radiance"
name_len = 21
name_fnv = "2222222222222222"
[[shader]]
role = "ambient.air"
name_len = 15
name_fnv = "3333333333333333"
[[shader]]
role = "ambient.miss"
name_len = 16
name_fnv = "4444444444444444"
[[shader]]
role = "ambient.depth"
name_len = 12
name_fnv = "5555555555555555"
[[shader]]
role = "pass.4"
hash = "00000000000000ff"
[[shader]]
role = "not_a_role"
hash = "1111111111111111"
[[table]]
name = "blocks"
file = "blocks.bin"
blake3 = "{}"
"#,
            hex_of(image),
            hex_of(stock_at_16),
            hex_of(table_hash)
        )
    }

    fn setup() -> (tempfile::TempDir, Vec<u8>, [u8; 32], String) {
        let dir = tempfile::tempdir().unwrap();
        let (bytes, hash) = image();
        let stock = *blake3::hash(&bytes[16..20]).as_bytes();
        let table = b"made-up table";
        std::fs::write(dir.path().join("blocks.bin"), table).unwrap();
        let text = profile_text(&hash, &stock, blake3::hash(table).as_bytes());
        (dir, bytes, hash, text)
    }

    #[test]
    fn a_profile_is_read_with_its_shaders_groups_and_tables() {
        let (dir, bytes, hash, text) = setup();
        let p = Profile::parse(&text, dir.path(), &hash).unwrap();
        assert!(p.plays(ShaderId::Hash(0x0123_4567_89ab_cdef), "bake"));
        assert_eq!(p.shaders("ambient.depth"), &[ShaderId::Name { len: 12, fnv: 0x5555_5555_5555_5555 }]);
        assert_eq!(p.family("pass.").count(), 1);
        // A role the engine does not know is left out, not an error.
        assert!(p.shaders("not_a_role").is_empty());
        let read = |at: u64, len: usize| bytes.get(at as usize..at as usize + len).map(<[u8]>::to_vec);
        assert_eq!(p.writes("wide", &Values::default(), read).unwrap(), vec![(16, vec![0x90; 4])]);
        assert_eq!(p.table("blocks").unwrap(), b"made-up table");
    }

    #[test]
    fn a_profile_for_another_executable_is_refused_whole() {
        let (dir, _, _, text) = setup();
        let other = [7u8; 32];
        assert!(matches!(Profile::parse(&text, dir.path(), &other), Err(Refused::Image { .. })));
    }

    #[test]
    fn a_name_of_three_bytes_or_the_empty_names_hash_is_refused() {
        let (dir, _, hash, text) = setup();
        let name = |len: &str, fnv: &str| {
            text.replacen(
                "role = \"ambient.depth\"\nname_len = 12\nname_fnv = \"5555555555555555\"",
                &format!("role = \"ambient.depth\"\nname_len = {len}\nname_fnv = \"{fnv}\""),
                1,
            )
        };
        // A name of length 0 to 3 matches the `CS_` prefix at every position
        // of every program (length 3 is the prefix itself): it would make the
        // role name everything.
        for len in ["0", "1", "2", "3"] {
            assert!(matches!(Profile::parse(&name(len, "5555555555555555"), dir.path(), &hash), Err(Refused::Entry(_))), "{len}");
        }
        // The empty name's FNV-1a is refused whatever the length says.
        assert!(matches!(Profile::parse(&name("12", "cbf29ce484222325"), dir.path(), &hash), Err(Refused::Entry(_))));
        // Four characters is a name.
        let p = Profile::parse(&name("4", "5555555555555555"), dir.path(), &hash).unwrap();
        assert_eq!(p.shaders("ambient.depth"), &[ShaderId::Name { len: 4, fnv: 0x5555_5555_5555_5555 }]);
    }

    #[test]
    fn the_switch_that_lets_another_executables_profile_be_used_takes_off_as_no() {
        for no in ["0", "off", "Off", "false", "FALSE", "no", " 0 "] {
            assert!(!any_exe_from(Some(no)), "{no:?}");
        }
        for yes in [None, Some("1"), Some("on"), Some("true"), Some("")] {
            assert!(any_exe_from(yes), "{yes:?}");
        }
        // A profile for another executable is refused with the switch off.
        let (dir, _, _, text) = setup();
        let other = [7u8; 32];
        assert!(matches!(
            Profile::parse_with(&text, dir.path(), &other, any_exe_from(Some("off"))),
            Err(Refused::Image { .. })
        ));
    }

    #[test]
    fn another_format_is_refused() {
        let (dir, _, hash, text) = setup();
        let text = text.replacen("format = 1", "format = 2", 1);
        assert_eq!(Profile::parse(&text, dir.path(), &hash).unwrap_err(), Refused::Format(2));
    }

    #[test]
    fn a_group_whose_stock_bytes_differ_is_refused_whole() {
        let (dir, mut bytes, hash, text) = setup();
        let p = Profile::parse(&text, dir.path(), &hash).unwrap();
        bytes[17] ^= 1;
        let read = |at: u64, len: usize| bytes.get(at as usize..at as usize + len).map(<[u8]>::to_vec);
        assert_eq!(p.writes("wide", &Values::default(), read).unwrap_err(), Refused::Stock { group: "wide".into(), offset: 16 });
        // Bytes that cannot be read are a difference too.
        assert!(p.writes("wide", &Values::default(), |_, _| None).is_err());
        assert!(matches!(p.writes("absent", &Values::default(), |_, _| None), Err(Refused::Missing(_))));
    }

    #[test]
    fn a_table_that_does_not_hash_as_said_is_refused() {
        let (dir, _, hash, text) = setup();
        let p = Profile::parse(&text, dir.path(), &hash).unwrap();
        std::fs::write(dir.path().join("blocks.bin"), b"other bytes").unwrap();
        assert!(matches!(p.table("blocks"), Err(Refused::Table(_))));
        std::fs::remove_file(dir.path().join("blocks.bin")).unwrap();
        assert!(matches!(p.table("blocks"), Err(Refused::Table(_))));
        assert!(matches!(p.table("absent"), Err(Refused::Missing(_))));
    }

    #[test]
    fn a_table_file_that_is_not_plain_is_passed_by_and_the_search_goes_on() {
        let (dir, _, hash, text) = setup();
        let p = Profile::parse(&text, dir.path(), &hash).unwrap();
        std::fs::remove_file(dir.path().join("blocks.bin")).unwrap();
        std::fs::create_dir(dir.path().join("blocks.bin")).unwrap();
        // A folder where the table file should be: the search goes on and
        // finds the copy under another name (the same hash).
        std::fs::write(dir.path().join("blocks (1).bin"), b"made-up table").unwrap();
        assert_eq!(p.table("blocks").unwrap(), b"made-up table");
        std::fs::remove_file(dir.path().join("blocks (1).bin")).unwrap();
        // Nothing loads: the reason that candidate was passed by is said,
        // not a bare "the file is not there".
        let why = p.table("blocks").unwrap_err().to_string();
        assert!(why.contains("blocks.bin") && why.contains("not a plain file"), "{why}");
    }

    #[test]
    fn malformed_entries_are_refused() {
        let (dir, _, hash, text) = setup();
        let short = text.replacen("0123456789abcdef", "0123", 1);
        assert!(matches!(Profile::parse(&short, dir.path(), &hash), Err(Refused::Entry(_))));
        let outside = text.replacen("blocks.bin", "../blocks.bin", 1);
        assert!(matches!(Profile::parse(&outside, dir.path(), &hash), Err(Refused::Entry(_))));
        let unknown_key = text.replacen("format = 1", "format = 1\nsurprise = 3", 1);
        assert!(matches!(Profile::parse(&unknown_key, dir.path(), &hash), Err(Refused::Unreadable(_))));
    }

    #[test]
    fn digests_and_code_patches_are_read() {
        let (dir, _, hash, text) = setup();
        let text = format!(
            "{text}\n[[shader]]\nrole = \"wave_wide\"\ndigest = \"00112233445566778899aabbccddeeff\"\n\
             [[code_patch]]\nrole = \"tiled_light_writers\"\ndigest = \"00112233445566778899aabbccddeeff\"\n\
             offset = 64\nexpect = \"01020304\"\nreplace = \"05060708\"\n"
        );
        let p = Profile::parse(&text, dir.path(), &hash).unwrap();
        let id = ShaderId::Digest([0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff]);
        assert!(p.plays(id, "wave_wide"));
        assert_eq!(p.code_patches("tiled_light_writers", id), &[CodePatch { offset: 64, expect: vec![1, 2, 3, 4], replace: vec![5, 6, 7, 8] }]);
        // The translation key changes with what decides translations.
        let plain = Profile::parse(&setup().3, dir.path(), &hash).unwrap();
        assert_ne!(p.translation_key(), plain.translation_key());
        // Expect and replace of different lengths refuse the profile.
        let uneven = text.replacen("replace = \"05060708\"", "replace = \"0506\"", 1);
        assert!(matches!(Profile::parse(&uneven, dir.path(), &hash), Err(Refused::Entry(_))));
    }

    #[test]
    fn templates_keep_bytes_and_take_the_engines_values() {
        let (dir, bytes, hash, text) = setup();
        let stock = hex_of(blake3::hash(&bytes[32..48]).as_bytes());
        let text = format!(
            "{text}\n[[patch]]\ngroup = \"out\"\noffset = 32\nstock_len = 16\nstock_blake3 = \"{stock}\"\nreplace = \"b8 {{rate:u32}} .. .. {{scene_scale:f32}} {{upscaler_mode:u8}}\"\n\n[[patch]]\ngroup = \"out\"\noffset = 64\nstock = \"{}\"\nreplace = \"....ff\"\n\n[[place]]\nname = \"frame_time\"\noffset = 0x40\n",
            hex_of(&bytes[64..68])
        );
        let p = Profile::parse(&text, dir.path(), &hash).unwrap();
        let read = |at: u64, len: usize| bytes.get(at as usize..at as usize + len).map(<[u8]>::to_vec);
        let values = Values::default().u32("rate", 60).f32("scene_scale", 0.5).u8("upscaler_mode", 3);
        let mut want = vec![0xb8];
        want.extend_from_slice(&60u32.to_le_bytes());
        let mut second = 0.5f32.to_le_bytes().to_vec();
        second.push(3);
        assert_eq!(p.writes("out", &values, read).unwrap(), vec![(32, want), (39, second), (66, vec![0xff])]);
        // A value not given: refused, nothing written.
        assert!(matches!(p.writes("out", &Values::default().u32("rate", 60), read), Err(Refused::Value { .. })));
        assert_eq!(p.place("frame_time"), Some(0x40));
    }

    #[test]
    fn a_place_past_the_image_is_not_used() {
        let (dir, _, hash, text) = setup();
        let text = format!("{text}\n[[place]]\nname = \"near\"\noffset = 0x40\n[[place]]\nname = \"far\"\noffset = 18446744073709551615\n");
        let p = Profile::parse(&text, dir.path(), &hash).unwrap();
        assert_eq!(p.place_within("near", 0x14, 4096), Some(0x40));
        assert_eq!(p.place_within("near", 0x14, 0x40), None, "the last byte read is past the image");
        // A garbled offset: `offset + len` wraps in a release build, so the
        // sum is checked and the place is not used.
        assert_eq!(p.place("far"), Some(u64::MAX));
        assert_eq!(p.place_within("far", 1, 4096), None);
        assert_eq!(p.place_within("absent", 1, 4096), None);
        assert_eq!(p.place_within("near", 0, 0x40), Some(0x40), "no bytes read, the offset itself is enough");
    }

    #[test]
    fn a_value_the_engine_does_not_fill_in_refuses_the_group_only() {
        let (dir, _, hash, text) = setup();
        let stock = "0".repeat(64);
        let text = format!("{text}\n[[patch]]\ngroup = \"newer\"\noffset = 80\nstock_blake3 = \"{stock}\"\nreplace = \"{{gamma:f32}}\"\n");
        let p = Profile::parse(&text, dir.path(), &hash).unwrap();
        assert!(matches!(p.group("newer"), Err(Refused::Entry(_))));
        assert!(p.group("wide").is_ok());
        // A width other than the value's own refuses the profile.
        let bad = text.replace("{gamma:f32}", "{rate:f32}");
        assert!(matches!(Profile::parse(&bad, dir.path(), &hash), Err(Refused::Entry(_))));
    }

    /// Whether the test runs with the switches at their defaults (another
    /// copy's profile used, no folder named by the environment).
    fn default_switches() -> bool {
        std::env::var_os("VICTORY_TITLE_PROFILE_DIR").is_none() && any_exe()
    }

    #[test]
    fn a_profile_is_installed_with_its_tables_and_then_found() {
        let (dir, _, hash, text) = setup();
        // A renamed download of both files.
        let chosen = dir.path().join("profile (1).toml");
        std::fs::write(&chosen, &text).unwrap();
        std::fs::rename(dir.path().join("blocks.bin"), dir.path().join("blocks (1).bin")).unwrap();
        let into = tempfile::tempdir().unwrap();
        let target = into.path().join("profiles");
        // Its own: the profile and its table go over under their own names.
        assert_eq!(install_file(&chosen, &hash, &target).unwrap(), target);
        assert!(target.join(FILE).exists() && target.join("blocks.bin").exists());
        if default_switches() {
            match status(Some(&target), &hash) {
                Status::Loaded(r) => {
                    assert!(same_place(&r.file, &target.join(FILE)), "{r:?}");
                    assert!(r.missing_tables.is_empty() && !r.exe_differs);
                    assert_eq!(r.groups, ["wide"]);
                }
                other => panic!("{other:?}"),
            }
            // For another copy of the executable: used without its groups.
            match status(Some(&target), &[7u8; 32]) {
                Status::Loaded(r) => assert!(r.exe_differs && r.groups.is_empty(), "{r:?}"),
                other => panic!("{other:?}"),
            }
        }
        // The table missing: refused, naming the file.
        let lone = tempfile::tempdir().unwrap();
        std::fs::write(lone.path().join(FILE), &text).unwrap();
        let err = install_file(&lone.path().join(FILE), &hash, &into.path().join("other")).unwrap_err();
        assert!(err.to_string().contains("blocks.bin"), "{err}");
        assert!(!into.path().join("other").exists());
        let empty = tempfile::tempdir().unwrap();
        if default_switches() {
            assert!(matches!(status(Some(empty.path()), &[9u8; 32]), Status::NotLoaded(_) | Status::Loaded(_) | Status::Refused(..)));
        }
    }

    #[test]
    fn a_profile_installs_without_an_optional_table() {
        let (dir, _, hash, text) = setup();
        let list = b"made-up pipeline list";
        let text = format!(
            "{text}[[table]]\nname = \"pipelines\"\nfile = \"pipelines.bin\"\nblake3 = \"{}\"\n",
            hex_of(blake3::hash(list).as_bytes())
        );
        let chosen = dir.path().join(FILE);
        std::fs::write(&chosen, &text).unwrap();
        let into = tempfile::tempdir().unwrap();
        // Missing: installed without it.
        let target = into.path().join("missing");
        assert_eq!(install_file(&chosen, &hash, &target).unwrap(), target);
        assert!(target.join(FILE).exists() && target.join("blocks.bin").exists() && !target.join("pipelines.bin").exists());
        // Damaged (a short download): installed without it, the error says so.
        std::fs::write(dir.path().join("pipelines.bin"), &list[..5]).unwrap();
        let p = Profile::parse(&text, dir.path(), &hash).unwrap();
        assert!(p.table("pipelines").unwrap_err().to_string().contains("damaged"));
        let target = into.path().join("damaged");
        assert_eq!(install_file(&chosen, &hash, &target).unwrap(), target);
        assert!(target.join("blocks.bin").exists() && !target.join("pipelines.bin").exists());
        // Sound: copied.
        std::fs::write(dir.path().join("pipelines.bin"), list).unwrap();
        let target = into.path().join("sound");
        install_file(&chosen, &hash, &target).unwrap();
        assert_eq!(std::fs::read(target.join("pipelines.bin")).unwrap(), list);
        // A required table missing still refuses the profile.
        std::fs::remove_file(dir.path().join("blocks.bin")).unwrap();
        assert!(install_file(&chosen, &hash, &into.path().join("no-blocks")).is_err());
    }

    #[test]
    fn an_install_that_fails_leaves_the_previous_one_whole() {
        let (dir, _, hash, text) = setup();
        let chosen = dir.path().join(FILE);
        std::fs::write(&chosen, &text).unwrap();
        let into = tempfile::tempdir().unwrap();
        let target = into.path().join("profiles");
        install_file(&chosen, &hash, &target).unwrap();
        let table = std::fs::read(target.join("blocks.bin")).unwrap();
        // The next download's table is damaged: its install is refused, and
        // the install that is there is still whole (not its profile.toml
        // beside a half-written table, and no half-written folder beside it).
        std::fs::write(dir.path().join("blocks.bin"), b"another download's bytes").unwrap();
        let err = install_file(&chosen, &hash, &target).unwrap_err();
        assert!(err.to_string().contains("blocks.bin"), "{err}");
        assert_eq!(std::fs::read(target.join("blocks.bin")).unwrap(), table);
        let names: Vec<String> =
            std::fs::read_dir(into.path()).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        assert_eq!(names, ["profiles"], "{names:?}");
        if default_switches() {
            match status(Some(&target), &hash) {
                Status::Loaded(r) => assert!(r.missing_tables.is_empty() && same_place(&r.file, &target.join(FILE)), "{r:?}"),
                other => panic!("{other:?}"),
            }
        }
    }

    #[test]
    fn an_install_refuses_a_profile_that_leaves_a_role_empty_until_it_is_allowed() {
        let (dir, _, hash, text) = setup();
        let chosen = dir.path().join(FILE);
        std::fs::write(&chosen, &text).unwrap();
        let into = tempfile::tempdir().unwrap();
        let target = into.path().join("profiles");
        // The whole profile installs as before.
        install_file(&chosen, &hash, &target).unwrap();
        let installed = std::fs::read(target.join(FILE)).unwrap();
        // A copy that names no shader for `face_shapes`: refused, with what
        // that costs, and the install that is there is untouched.
        let incomplete = text.replacen("role = \"face_shapes\"", "role = \"not_a_role\"", 1);
        std::fs::write(&chosen, &incomplete).unwrap();
        let err = install_file(&chosen, &hash, &target).unwrap_err();
        let (refused, reported) = match &err {
            Refused::EmptyRoles { refused, reported } => (refused, reported),
            other => panic!("{other:?}"),
        };
        assert!(refused.iter().any(|&(role, why)| role == "face_shapes" && !why.is_empty()), "{err}");
        assert!(!refused.iter().any(|&(role, _)| role == "bake"));
        assert!(reported.is_empty(), "the fixture names both report-only roles: {reported:?}");
        assert!(err.to_string().contains("face_shapes"), "{err}");
        assert!(!err.to_string().contains("lds_unbounded"), "a report-only role is not in the refusal: {err}");
        assert_eq!(std::fs::read(target.join(FILE)).unwrap(), installed);
        // Table validation runs before the role check: the same profile with
        // a damaged table is said as a damaged table, not as an empty role.
        std::fs::write(dir.path().join("blocks.bin"), b"damaged").unwrap();
        let broken = install_file(&chosen, &hash, &target).unwrap_err();
        assert!(matches!(broken, Refused::Table(_)), "{broken:?}");
        std::fs::write(dir.path().join("blocks.bin"), b"made-up table").unwrap();
        if default_switches() {
            match status(Some(&target), &hash) {
                Status::Loaded(r) => assert_eq!(r.roles, LOAD_BEARING_ROLES.len(), "{r:?}"),
                other => panic!("{other:?}"),
            }
        }
        // The flag installs it anyway, and the roles it leaves empty come back
        // to be said.
        let (path, empty) = install_file_with(&chosen, &hash, &target, true).unwrap();
        assert_eq!(path, target);
        assert!(empty.iter().any(|&(role, _)| role == "face_shapes"));
        if default_switches() {
            match status(Some(&target), &hash) {
                Status::Loaded(r) => assert_eq!(r.roles, LOAD_BEARING_ROLES.len() - 1, "{r:?}"),
                other => panic!("{other:?}"),
            }
        }
    }

    #[test]
    fn an_install_names_a_report_only_role_and_goes_on() {
        let (dir, _, hash, text) = setup();
        let chosen = dir.path().join(FILE);
        // The two roles whose absence this title cannot fill: named with their
        // cost, never a refusal (the old tree's switch was never set, and the
        // other is read only with a switch nothing sets).
        let without = text
            .replacen("[[shader]]\nrole = \"lds_unbounded\"\nhash = \"0123456789abcde9\"\n", "", 1)
            .replacen(
                "[[shader]]\nrole = \"probe_ray_activation\"\nname_len = 28\nname_fnv = \"4a105f92c2a38ecc\"\n",
                "",
                1,
            );
        std::fs::write(&chosen, &without).unwrap();
        let into = tempfile::tempdir().unwrap();
        let target = into.path().join("profiles");
        let (path, empty) = install_file_with(&chosen, &hash, &target, false).unwrap();
        assert_eq!(path, target);
        let named: Vec<&str> = empty.iter().map(|(role, _)| *role).collect();
        assert_eq!(named, ["lds_unbounded", "probe_ray_activation"], "{empty:?}");
        assert!(empty.iter().all(|(_, why)| !why.is_empty()));
        if default_switches() {
            match status(Some(&target), &hash) {
                Status::Loaded(r) => assert_eq!(r.roles, LOAD_BEARING_ROLES.len() - 2, "{r:?}"),
                other => panic!("{other:?}"),
            }
        }
        // The old entry point installs it too: a report-only role is not a
        // refusal.
        let again = into.path().join("again");
        assert_eq!(install_file(&chosen, &hash, &again).unwrap(), again);
    }

    #[test]
    fn a_fill_that_fails_leaves_the_previous_install_whole() {
        let (dir, _, hash, text) = setup();
        let chosen = dir.path().join(FILE);
        std::fs::write(&chosen, &text).unwrap();
        let into = tempfile::tempdir().unwrap();
        let target = into.path().join("profiles");
        install_file(&chosen, &hash, &target).unwrap();
        let table = std::fs::read(target.join("blocks.bin")).unwrap();
        // The launcher's own step (the BCPack table file it adds) fails after
        // the profile and its tables are staged: the stage is removed, the
        // install that is there is still whole, and nothing `.new-` is left.
        let err =
            install_file_then(&chosen, &hash, &target, |_, _| Err(Refused::Table("bcpack: no table file".into()))).unwrap_err();
        assert!(err.to_string().contains("bcpack"), "{err}");
        assert_eq!(std::fs::read(target.join("blocks.bin")).unwrap(), table);
        let names: Vec<String> =
            std::fs::read_dir(into.path()).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        assert_eq!(names, ["profiles"], "{names:?}");
        if default_switches() {
            match status(Some(&target), &hash) {
                Status::Loaded(r) => assert!(r.missing_tables.is_empty() && same_place(&r.file, &target.join(FILE)), "{r:?}"),
                other => panic!("{other:?}"),
            }
        }
    }

    #[test]
    fn an_install_clears_folders_another_process_left_beside_the_target() {
        let (dir, _, hash, text) = setup();
        let chosen = dir.path().join(FILE);
        std::fs::write(&chosen, &text).unwrap();
        let into = tempfile::tempdir().unwrap();
        let target = into.path().join("profiles");
        // What an install of another process left when it was killed: one
        // folder staged before the swap and one set aside by the swap. Both
        // hold a profile, which is why the next install removes them.
        for what in ["new-999999", "old-999999"] {
            let leftover = into.path().join(format!("profiles.{what}"));
            std::fs::create_dir(&leftover).unwrap();
            std::fs::write(leftover.join(FILE), "half an install").unwrap();
        }
        // Anything else beside the target is not an install's and stays.
        std::fs::create_dir(into.path().join("notes")).unwrap();
        install_file(&chosen, &hash, &target).unwrap();
        let names: Vec<String> =
            std::fs::read_dir(into.path()).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        assert_eq!(names, ["notes", "profiles"], "{names:?}");
        if default_switches() {
            match status(Some(&target), &hash) {
                Status::Loaded(r) => assert!(r.missing_tables.is_empty() && same_place(&r.file, &target.join(FILE)), "{r:?}"),
                other => panic!("{other:?}"),
            }
        }
    }

    #[test]
    fn a_table_file_over_the_cap_is_refused_before_it_is_read() {
        let (dir, _, hash, text) = setup();
        // A sparse file one byte over the cap: cheap to make, and its size
        // alone is what refuses it (nothing reads it).
        let big = dir.path().join("pipelines.bin");
        std::fs::File::create(&big).unwrap().set_len(MAX_TABLE_SIZE + 1).unwrap();
        let text = format!("{text}[[table]]\nname = \"pipelines\"\nfile = \"pipelines.bin\"\nblake3 = \"{}\"\n", hex_of(&[0u8; 32]));
        let chosen = dir.path().join(FILE);
        std::fs::write(&chosen, &text).unwrap();
        let p = Profile::parse(&text, dir.path(), &hash).unwrap();
        let why = p.table("pipelines").unwrap_err().to_string();
        assert!(why.contains("more than") && why.contains(&MAX_TABLE_SIZE.to_string()), "{why}");
        // The status says the table is missing and why, not just that it is
        // missing: the launcher's line has `tables=missing:pipelines(over-cap)`.
        if default_switches() {
            match status(Some(dir.path()), &hash) {
                Status::Loaded(r) => assert_eq!(
                    r.missing_tables,
                    [("pipelines".to_string(), "pipelines.bin".to_string(), Some("over-cap"))]
                ),
                other => panic!("{other:?}"),
            }
        }
        // An optional table that big is left out, as one that is missing is.
        let into = tempfile::tempdir().unwrap();
        let target = into.path().join("profiles");
        install_file(&chosen, &hash, &target).unwrap();
        assert!(target.join(FILE).exists() && target.join("blocks.bin").exists() && !target.join("pipelines.bin").exists());
        // A required one that big refuses the install, before it is written.
        // (The old file is removed, not renamed: a renamed copy beside the
        // profile hashes right and is found — one bad candidate does not end
        // the search.)
        std::fs::remove_file(dir.path().join("blocks.bin")).unwrap();
        std::fs::File::create(dir.path().join("blocks.bin")).unwrap().set_len(MAX_TABLE_SIZE + 1).unwrap();
        let other = into.path().join("other");
        let err = install_file(&chosen, &hash, &other).unwrap_err();
        assert!(err.to_string().contains("more than"), "{err}");
        assert!(!other.exists());
    }

    #[test]
    fn an_install_loads_its_tables_and_replaces_an_earlier_one() {
        let (dir, _, hash, text) = setup();
        let chosen = dir.path().join(FILE);
        std::fs::write(&chosen, &text).unwrap();
        let into = tempfile::tempdir().unwrap();
        let target = into.path().join("profiles");
        install_file(&chosen, &hash, &target).unwrap();
        // A second download with another table: the folder is swapped whole,
        // and what it now holds is what a status reads.
        let second = b"the second download's table";
        std::fs::write(dir.path().join("blocks.bin"), second).unwrap();
        let text = text.replace(&hex_of(blake3::hash(b"made-up table").as_bytes()), &hex_of(blake3::hash(second).as_bytes()));
        std::fs::write(&chosen, &text).unwrap();
        install_file(&chosen, &hash, &target).unwrap();
        assert_eq!(std::fs::read(target.join("blocks.bin")).unwrap(), second);
        let names: Vec<String> =
            std::fs::read_dir(into.path()).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        assert_eq!(names, ["profiles"], "{names:?}");
        if default_switches() {
            match status(Some(&target), &hash) {
                Status::Loaded(r) => {
                    assert!(r.missing_tables.is_empty(), "{r:?}");
                    assert_eq!(r.tables, ["blocks"]);
                }
                other => panic!("{other:?}"),
            }
        }
    }

    #[test]
    fn a_profile_for_another_copy_keeps_its_roles_and_tables_but_not_its_groups() {
        let (dir, _, _, text) = setup();
        let other = [7u8; 32];
        let p = Profile::parse_with(&text, dir.path(), &other, true).unwrap();
        assert!(p.exe_differs());
        assert!(p.group_names().is_empty() && p.place("frame_time").is_none());
        assert!(p.plays(ShaderId::Hash(0x0123_4567_89ab_cdef), "bake"));
        assert_eq!(p.table("blocks").unwrap(), b"made-up table");
        assert!(matches!(Profile::parse_with(&text, dir.path(), &other, false), Err(Refused::Image { .. })));
    }

    #[test]
    fn install_steps_are_not_places_a_profile_is_looked_for_in() {
        assert!(mid_install(Path::new("profiles.new-1234")));
        assert!(mid_install(Path::new("C:\\x\\0badc0de.new-42")));
        assert!(mid_install(Path::new("0badc0de.old-0")));
        // A folder named like one but without a pid is someone else's name.
        assert!(!mid_install(Path::new("profiles.old")));
        assert!(!mid_install(Path::new("my.new-folder")));
        assert!(!mid_install(Path::new("profiles")));
        // The walk of places skips one beside the executable.
        let dir = tempfile::tempdir().unwrap();
        let step = dir.path().join("profiles.new-1234");
        std::fs::create_dir(&step).unwrap();
        assert!(!places(Some(dir.path()), &[7u8; 32]).iter().any(|p| same_place(p, &step)));
    }

    #[test]
    fn profiles_are_found_in_subfolders_and_under_renamed_names() {
        let (dir, _, hash, text) = setup();
        // An archive unpacked as it is: both files one folder down.
        let sub = dir.path().join("install");
        std::fs::create_dir(&sub).unwrap();
        std::fs::write(sub.join(FILE), &text).unwrap();
        std::fs::rename(dir.path().join("blocks.bin"), sub.join("blocks.bin")).unwrap();
        if !default_switches() {
            return;
        }
        let found = find(Some(dir.path()), &hash).expect("the profile one folder down");
        assert!(same_place(found.file(), &sub.join(FILE)));
        assert_eq!(found.table("blocks").unwrap(), b"made-up table");
        // A renamed copy in the folder itself comes first; the other is said.
        std::fs::write(dir.path().join("profile (2).toml"), &text).unwrap();
        match status(Some(dir.path()), &hash) {
            Status::Loaded(r) => {
                assert!(same_place(&r.file, &dir.path().join("profile (2).toml")), "{r:?}");
                assert!(r.others.iter().any(|o| same_place(o, &sub.join(FILE))), "{r:?}");
                // Its table is found in the other places too.
                assert!(r.missing_tables.is_empty(), "{r:?}");
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_missing_table_is_said_by_the_status() {
        let (dir, _, hash, text) = setup();
        std::fs::remove_file(dir.path().join("blocks.bin")).unwrap();
        std::fs::write(dir.path().join(FILE), &text).unwrap();
        if !default_switches() {
            return;
        }
        match status(Some(dir.path()), &hash) {
            Status::Loaded(r) => assert_eq!(r.missing_tables, [("blocks".to_string(), "blocks.bin".to_string(), None)]),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn profile_text_is_read_as_utf8_or_utf16() {
        assert_eq!(decode_text(b"format = 1").as_deref(), Some("format = 1"));
        assert_eq!(decode_text(b"\xef\xbb\xbfformat = 1").as_deref(), Some("format = 1"));
        let mut le = vec![0xff, 0xfe];
        le.extend("format = 1".encode_utf16().flat_map(u16::to_le_bytes));
        assert_eq!(decode_text(&le).as_deref(), Some("format = 1"));
        let mut be = vec![0xfe, 0xff];
        be.extend("format = 1".encode_utf16().flat_map(u16::to_be_bytes));
        assert_eq!(decode_text(&be).as_deref(), Some("format = 1"));
        assert!(decode_text(&[0xff, 0xfe, 0x41]).is_none());
        assert!(decode_text(&[0xc3, 0x28]).is_none());
    }

    #[test]
    fn a_newer_format_with_new_keys_is_said_as_such() {
        let (dir, _, hash, text) = setup();
        let text = text.replacen("format = 1", "format = 2\nnew_key = true", 1);
        assert_eq!(Profile::parse(&text, dir.path(), &hash).unwrap_err(), Refused::Format(2));
    }

    #[test]
    fn overlapping_patch_sites_are_refused() {
        let (dir, _, hash, text) = setup();
        let stock = "0".repeat(64);
        let text = format!("{text}\n[[patch]]\ngroup = \"other\"\noffset = 18\nstock_blake3 = \"{stock}\"\nreplace = \"9090\"\n");
        assert!(matches!(Profile::parse(&text, dir.path(), &hash), Err(Refused::Entry(_))));
    }

    #[test]
    fn a_table_file_must_be_a_plain_name() {
        let (dir, _, hash, text) = setup();
        for name in ["C:blocks.bin", "blocks.bin:stream", "sub/blocks.bin"] {
            let bad = text.replacen("file = \"blocks.bin\"", &format!("file = \"{name}\""), 1);
            assert!(matches!(Profile::parse(&bad, dir.path(), &hash), Err(Refused::Entry(_))), "{name}");
        }
    }

    #[test]
    fn the_translation_key_follows_only_what_decides_translations() {
        let (dir, _, hash, text) = setup();
        let base = Profile::parse(&text, dir.path(), &hash).unwrap().translation_key();
        // Another bake shader (not a translator's role): the same key.
        let more_bake = format!("{text}\n[[shader]]\nrole = \"bake\"\nhash = \"fedcba9876543210\"\n");
        assert_eq!(Profile::parse(&more_bake, dir.path(), &hash).unwrap().translation_key(), base);
        // A shader of a translator's role: another key.
        let wide = format!("{text}\n[[shader]]\nrole = \"wave_wide\"\ndigest = \"00112233445566778899aabbccddeeff\"\n");
        assert_ne!(Profile::parse(&wide, dir.path(), &hash).unwrap().translation_key(), base);
        // One told by hash, which the translator never matches: left out, the same key.
        let by_hash = format!("{text}\n[[shader]]\nrole = \"wave_wide\"\nhash = \"fedcba9876543210\"\n");
        assert_eq!(Profile::parse(&by_hash, dir.path(), &hash).unwrap().translation_key(), base);
    }

    #[test]
    fn a_shader_told_in_a_way_its_role_never_matches_is_left_out() {
        let (dir, _, hash, text) = setup();
        let text = format!(
            "{text}\n[[shader]]\nrole = \"bake\"\ndigest = \"00112233445566778899aabbccddeeff\"\n\
             [[shader]]\nrole = \"shadow_rays\"\nhash = \"fedcba9876543210\"\n\
             [[shader]]\nrole = \"shadow_rays\"\nname_len = 9\nname_fnv = \"0123456789abcdef\"\n"
        );
        let p = Profile::parse(&text, dir.path(), &hash).unwrap();
        assert_eq!(p.shaders("bake"), &[ShaderId::Hash(0x0123_4567_89ab_cdef)]);
        assert_eq!(p.shaders("shadow_rays"), &[ShaderId::Name { len: 9, fnv: 0x0123_4567_89ab_cdef }]);
    }

    /// The two lists name exactly the roles this build reads, in order: a role
    /// moved between them, added or lost fails here rather than following the
    /// constant into the count. The refusal uses the first list; both count
    /// for `roles=<n>/<N>`.
    #[test]
    fn the_role_lists_name_exactly_the_roles_this_build_reads() {
        let refuse: Vec<&str> = vec![
            "bake",
            "bake_geometry",
            "face_shapes",
            "interface_composite",
            "scene_input",
            "leave_out",
            "rt_resolve",
            "ambient.resolve",
            "ambient.radiance",
            "ambient.air",
            "ambient.miss",
            "water.leave_out",
        ];
        let report: Vec<&str> = vec!["lds_unbounded", "probe_ray_activation"];
        let names = |list: &[(&'static str, &'static str)]| list.iter().map(|(role, _)| *role).collect::<Vec<_>>();
        assert_eq!(names(REFUSE_EMPTY_ROLES), refuse);
        assert_eq!(names(REPORT_ONLY_ROLES), report);
        assert_eq!(names(LOAD_BEARING_ROLES), refuse.iter().chain(report.iter()).copied().collect::<Vec<_>>());
        assert!(
            REFUSE_EMPTY_ROLES.iter().all(|(role, _)| !REPORT_ONLY_ROLES.iter().any(|(other, _)| other == role)),
            "a role is in both lists"
        );
        assert!(LOAD_BEARING_ROLES.iter().all(|(_, why)| !why.is_empty()));
    }

    /// docs/title-profile-format.md's role table has one row per role, with
    /// the identity the code matches it by, and its list of translator roles
    /// is [`TRANSLATOR_ROLES`].
    #[test]
    fn the_format_doc_says_every_role_as_the_code_reads_it() {
        let doc = include_str!("../../../docs/title-profile-format.md");
        let rows: Vec<(String, String)> = doc
            .lines()
            .filter_map(|l| {
                let cells: Vec<&str> = l.strip_prefix("| `")?.split('|').map(str::trim).collect();
                Some((cells[0].trim_end_matches('`').to_string(), cells.get(1)?.to_string()))
            })
            .filter(|(_, kind)| ["hash", "digest", "name"].contains(&kind.as_str()))
            .collect();
        for &role in ROLES {
            let written = role.strip_suffix('.').map_or(role.to_string(), |family| format!("{family}.*"));
            let sample = role.strip_suffix('.').map_or(role.to_string(), |family| format!("{family}.x"));
            let row = rows.iter().find(|(r, _)| *r == written).unwrap_or_else(|| panic!("no row for {written}"));
            assert_eq!(row.1, identity_of(&sample), "{written}");
        }
        assert_eq!(rows.len(), ROLES.len(), "a row for a role the code does not know");
        let listed = doc.lines().find_map(|l| l.strip_prefix("Translator roles: ")).expect("the translator roles line");
        let listed: Vec<&str> = listed.trim_end_matches('.').split(", ").map(|r| r.trim_matches('`')).collect();
        assert_eq!(listed, TRANSLATOR_ROLES);
    }

    #[test]
    fn roles_are_known_by_name_or_family() {
        assert!(known_role("bake"));
        assert!(known_role("water.light"));
        assert!(!known_role("water."));
        assert!(!known_role("bakery"));
        assert!(!known_role("ambient"));
    }

    #[test]
    fn a_profile_for_this_executable_wins_over_one_for_another_copy() {
        let (dir, _, hash, text) = setup();
        std::fs::write(dir.path().join(FILE), &text).unwrap();
        let other = tempfile::tempdir().unwrap();
        // One for another executable alone: used without its groups.
        std::fs::write(other.path().join(FILE), text.replace(&hex_of(&hash), &hex_of(&[9u8; 32]))).unwrap();
        if !default_switches() {
            return;
        }
        assert!(find(Some(other.path()), &hash).is_some_and(|p| p.exe_differs()));
        assert!(find(Some(dir.path()), &hash).is_some_and(|p| !p.exe_differs()));
        // Both in one place: the one for this executable is used.
        std::fs::write(dir.path().join("profile-old.toml"), text.replace(&hex_of(&hash), &hex_of(&[9u8; 32]))).unwrap();
        std::fs::rename(dir.path().join(FILE), dir.path().join("profile-zz.toml")).unwrap();
        let p = find(Some(dir.path()), &hash).unwrap();
        assert!(!p.exe_differs() && p.file().ends_with("profile-zz.toml"));
    }

    #[test]
    fn places_are_said_once_each_and_the_folder_given_comes_before_its_subfolders() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("a")).unwrap();
        let all = places(Some(dir.path()), &[1u8; 32]);
        let at = |p: &Path| all.iter().position(|q| same_place(q, p));
        assert!(at(dir.path()).unwrap() < at(&dir.path().join("a")).unwrap());
        for (i, p) in all.iter().enumerate() {
            assert!(!all[..i].iter().any(|q| same_place(q, p)), "{p:?} twice");
        }
    }
}
