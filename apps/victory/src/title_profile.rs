//! Finding and installing the title profile (`docs/title-profile-format.md`),
//! the same way for every process that needs it: the run, and the shader
//! commands whose translations it decides (`victory shaders`, `victory warm`).
//! Also the BCPack table file, which is looked for with the profile and
//! without one.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use victory_formats::bcpack::TABLES_SIZE;
use victory_profile::{Profile, Status};

/// The name a BCPack table file is looked for under ([`find_bcpack`]).
const BCPACK_FILE: &str = "bcpack-tables.bin";

/// The title's executable and the BLAKE3 hash of its file, once [`load`]
/// (or [`profile_for`]) has hashed it: the BCPack search and the processes
/// this one starts use them.
static TITLE: OnceLock<(PathBuf, [u8; 32])> = OnceLock::new();

/// The title's executable for `given`: itself, or the one executable in a
/// folder (the launcher and `victory run <folder>` give the folder).
pub(crate) fn executable(given: &Path) -> anyhow::Result<PathBuf> {
    crate::run::title_executable(given)
}

/// The BLAKE3 hash of the file at `path`, read as a stream (an executable is
/// 100 MB and more: it is not read whole for this).
fn hash_file(path: &Path) -> std::io::Result<[u8; 32]> {
    let file = std::fs::File::open(path)?;
    let mut hasher = blake3::Hasher::new();
    hasher.update_reader(file)?;
    Ok(*hasher.finalize().as_bytes())
}

/// A file's size and last write time, which a hash handed down is tied to.
fn stamp(path: &Path) -> Option<String> {
    let meta = std::fs::metadata(path).ok()?;
    let written = meta.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?.as_nanos();
    Some(format!("{}:{written}", meta.len()))
}

/// The hash a parent process handed down for `exe` ([`child_env`]): only
/// for the file `VICTORY_TITLE_EXE` names, and only while its size and
/// write time are still those `VICTORY_EXE_STAMP` gives.
fn handed_down(exe: &Path) -> Option<[u8; 32]> {
    let named = PathBuf::from(std::env::var_os("VICTORY_TITLE_EXE")?);
    let (a, b) = (std::fs::canonicalize(named).ok()?, std::fs::canonicalize(exe).ok()?);
    if a != b || std::env::var("VICTORY_EXE_STAMP").ok()? != stamp(exe)? {
        return None;
    }
    let hex = std::env::var("VICTORY_EXE_BLAKE3").ok()?;
    let hex = hex.trim();
    if hex.len() != 64 {
        return None;
    }
    let bytes: Option<Vec<u8>> = (0..64).step_by(2).map(|i| u8::from_str_radix(hex.get(i..i + 2)?, 16).ok()).collect();
    <[u8; 32]>::try_from(bytes?).ok()
}

/// The BLAKE3 hash of the title's executable `exe`: the one a parent process
/// handed down for this same unchanged file (`VICTORY_EXE_BLAKE3`), else
/// read and hashed.
pub(crate) fn exe_hash(exe: &Path) -> std::io::Result<[u8; 32]> {
    match handed_down(exe) {
        Some(hash) => Ok(hash),
        None => hash_file(exe),
    }
}

/// The variables that hand the title's executable and its hash to a process
/// this one starts, so it need not hash the file again ([`exe_hash`]). None
/// before the executable is hashed.
pub(crate) fn child_env() -> Vec<(&'static str, OsString)> {
    let Some((exe, hash)) = TITLE.get() else { return Vec::new() };
    let Some(stamp) = stamp(exe) else { return Vec::new() };
    vec![
        ("VICTORY_TITLE_EXE", exe.clone().into_os_string()),
        ("VICTORY_EXE_BLAKE3", victory_profile::hex_of(hash).into()),
        ("VICTORY_EXE_STAMP", stamp.into()),
    ]
}

/// The title profile for `given` (an executable or its folder), if one is
/// there; `None`, with a line, if the executable cannot be found or read.
pub(crate) fn profile_for(given: &Path) -> Option<Profile> {
    let exe = match executable(given) {
        Ok(exe) => exe,
        Err(e) => {
            eprintln!("no title profile: {e}");
            return None;
        }
    };
    match exe_hash(&exe) {
        Ok(hash) => {
            let _ = TITLE.set((exe.clone(), hash));
            let found = victory_profile::find(exe.parent(), &hash);
            if let Some(p) = &found
                && p.exe_differs()
            {
                unchanged_copy(&exe, p.image());
            }
            found
        }
        Err(e) => {
            eprintln!("the executable {} could not be read for its title profile ({e}): none", exe.display());
            None
        }
    }
}

/// With a profile for another copy of the executable: whether a copy kept
/// beside it (a `.bak`, `.orig` or other file named after it) is the one the
/// profile is for, and if so says to put it back.
fn unchanged_copy(exe: &Path, image: &[u8; 32]) {
    let (Some(dir), Some(name)) = (exe.parent(), exe.file_name()) else { return };
    let name = name.to_string_lossy().to_ascii_lowercase();
    let stem = Path::new(&name).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let candidates: Vec<PathBuf> = entries
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .map(|e| e.path())
        .filter(|p| {
            let n = p.file_name().map(|n| n.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
            n != name && (n.starts_with(&name) || (n.starts_with(&stem) && (n.ends_with(".bak") || n.ends_with(".orig"))))
        })
        .take(4)
        .collect();
    for copy in candidates {
        if hash_file(&copy).is_ok_and(|h| &h == image) {
            eprintln!(
                "title profile: it is for {}, the kept copy of the executable: put that copy back in place of {} to get the profile's output size, upscaler and frame-rate groups",
                copy.display(),
                exe.display()
            );
            return;
        }
    }
}

/// Finds and installs the run's title profile for `given`, once a process,
/// before anything asks it.
pub(crate) fn load(given: &Path) {
    victory_profile::install(profile_for(given));
}

/// Whether `bytes` are a BCPack table file this engine reads.
fn usable(bytes: &[u8]) -> Result<(), String> {
    victory_formats::bcpack::Tables::parse(bytes).map(drop).map_err(|e| e.to_string())
}

/// A BCPack table file's bytes. Its size is read from the metadata first and
/// must be exactly the one size every BCPack table file has, so a stray or
/// half-written `bcpack*.bin` beside the executable is refused here, not read
/// (and allocated) whole to be parsed. What is read is still parsed: a file of
/// the right size can be damaged.
fn bcpack_bytes(path: &Path) -> Result<Vec<u8>, String> {
    let meta = std::fs::metadata(path).map_err(|e| e.to_string())?;
    if !meta.is_file() {
        return Err(format!("{} is not a plain file", path.display()));
    }
    if meta.len() != TABLES_SIZE as u64 {
        return Err(format!("{} is {} bytes where a BCPack table file is {TABLES_SIZE}", path.display(), meta.len()));
    }
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    usable(&bytes).map(|()| bytes)
}

/// The `bcpack*.bin` files in `dir`, by name.
fn bcpack_files(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut out: Vec<PathBuf> = entries
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .map(|e| e.path())
        .filter(|p| {
            let n = p.file_name().map(|n| n.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
            n.starts_with("bcpack") && n.ends_with(".bin")
        })
        .collect();
    out.sort();
    out
}

/// The BCPack table file's bytes and where they came from, from the first of:
/// 1. the file `VICTORY_BCPACK_TABLES` names;
/// 2. the title profile's `bcpack` table (checked against the hash it gives);
/// 3. a `bcpack*.bin` file (`bcpack-tables.bin`, a renamed copy) in the
///    places a profile is looked for ([`victory_profile::places`]), so the
///    table file works with no profile, or beside one that does not name it.
///
/// Each must parse; one that does not is said, and the next is tried.
fn find_bcpack(profile: Option<&Profile>, exe_dir: Option<&Path>, hash: &[u8; 32]) -> Result<(Vec<u8>, String), String> {
    if victory_profile::turned_off() {
        return Err("no BCPack table file looked for (VICTORY_TITLE_PROFILE=off)".into());
    }
    if let Some(path) = std::env::var_os("VICTORY_BCPACK_TABLES").map(PathBuf::from) {
        match bcpack_bytes(&path) {
            Ok(bytes) => return Ok((bytes, format!("{} (VICTORY_BCPACK_TABLES)", path.display()))),
            Err(e) => eprintln!("BCPack: the table file VICTORY_BCPACK_TABLES names, {}, is not usable ({e}): looked for elsewhere", path.display()),
        }
    }
    if let Some(p) = profile
        && p.table_entry("bcpack").is_some()
    {
        match p.table_exact("bcpack", TABLES_SIZE as u64).map_err(|e| e.to_string()).and_then(|b| usable(&b).map(|()| b)) {
            Ok(bytes) => {
                let from = p.table_path("bcpack").map_or_else(String::new, |f| f.display().to_string());
                return Ok((bytes, format!("{from} (title profile)")));
            }
            Err(e) => eprintln!("BCPack: the title profile's table file is not usable ({e}): looked for elsewhere"),
        }
    }
    for dir in victory_profile::places(exe_dir, hash) {
        for path in bcpack_files(&dir) {
            match bcpack_bytes(&path) {
                Ok(bytes) => return Ok((bytes, path.display().to_string())),
                Err(e) => eprintln!("BCPack: {} is named as a table file but is not one ({e}): passed by", path.display()),
            }
        }
    }
    Err("no BCPack table file: none named by VICTORY_BCPACK_TABLES, none in a title profile (table \"bcpack\"), and no bcpack-tables.bin \
         beside the title, this program, the launcher or an installed profile"
        .into())
}

/// The BCPack format's table file for the run (it is not part of this
/// repository, `docs/asset-policy.md`; [`find_bcpack`]), or why there is
/// none. After [`load`].
pub(crate) fn bcpack_tables() -> Result<Vec<u8>, String> {
    let (exe_dir, hash) = match TITLE.get() {
        Some((exe, hash)) => (exe.parent().map(Path::to_path_buf), *hash),
        None => (None, [0; 32]),
    };
    let found = find_bcpack(victory_profile::get(), exe_dir.as_deref(), &hash);
    match &found {
        Ok((bytes, from)) => eprintln!("BCPack: the table file {from} is used ({} bytes)", bytes.len()),
        Err(why) => eprintln!("BCPack: {why}; packed textures are filled flat grey"),
    }
    found.map(|(bytes, _)| bytes)
}

/// [`load`] for the shader commands: `VICTORY_TITLE_EXE`, else the first
/// folder they are given to search, else the configured title folder.
/// Without any, none.
pub(crate) fn load_configured(paths: &[PathBuf]) {
    // `VICTORY_TITLE_EXE` (the launcher sets it): the executable itself, so
    // that a folder of several needs no guess.
    let given = std::env::var_os("VICTORY_TITLE_EXE")
        .map(PathBuf::from)
        .or_else(|| paths.first().cloned())
        .or_else(|| victory_core::Config::load().ok().and_then(|cfg| cfg.game_dir));
    match given {
        Some(given) => load(&given),
        None => victory_profile::install(None),
    }
}

/// Text for one field of a `PROFILE` line: one line, no field separator.
fn field(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ").replace(" | ", " / ").replace('|', "/")
}

/// How many of the roles the engine reads at run time
/// ([`victory_profile::LOAD_BEARING_ROLES`]) the profile names shaders for, of
/// how many: the `roles=<n>/<N>` field.
fn roles_of(report: &victory_profile::Report) -> (usize, usize) {
    (report.roles, victory_profile::LOAD_BEARING_ROLES.len())
}

/// The one-line answer for the launcher (it takes the line that starts with
/// `PROFILE `):
/// - `PROFILE loaded <folder> | groups=<a,b> | tables=ok|missing:<name>[(<why>),..] | roles=<n>/<N> | bcpack=ok|missing | file=<profile file>`
///   (`<why>` is `over-cap`, `not-a-file`, `differs` or `unreadable`; the
///   launcher stamps its shader stage with the file's contents),
///   then ` | exe=differs` for a profile of another copy of the executable
///   (its patch groups are not used) and ` | others=<files>` for copies not used;
/// - `PROFILE not-loaded | searched=<folder>;<folder>;.. | bcpack=ok|missing`;
/// - `PROFILE refused <why> | <file>`.
pub(crate) fn status_line(exe: &Path, hash: &[u8; 32]) -> String {
    let dir = exe.parent();
    let bcpack_found = |profile_has: bool| if profile_has || find_bcpack(None, dir, hash).is_ok() { "ok" } else { "missing" };
    match victory_profile::status(dir, hash) {
        Status::Loaded(r) => {
            let folder = r.file.parent().map_or_else(String::new, |d| d.display().to_string());
            let tables = if r.missing_tables.is_empty() {
                "ok".to_string()
            } else {
                let named: Vec<String> = r
                    .missing_tables
                    .iter()
                    .map(|(name, _, why)| why.map_or_else(|| name.clone(), |why| format!("{name}({why})")))
                    .collect();
                format!("missing:{}", named.join(","))
            };
            let profile_bcpack = r.tables.iter().any(|t| t == "bcpack") && !r.missing_tables.iter().any(|(t, _, _)| t == "bcpack");
            let (n, of) = roles_of(&r);
            let mut line = format!(
                "PROFILE loaded {} | groups={} | tables={tables} | roles={n}/{of} | bcpack={} | file={}",
                field(&folder),
                r.groups.join(","),
                bcpack_found(profile_bcpack),
                field(&r.file.display().to_string())
            );
            if r.exe_differs {
                line.push_str(" | exe=differs");
            }
            if !r.others.is_empty() {
                let others: Vec<String> = r.others.iter().map(|o| field(&o.display().to_string())).collect();
                line.push_str(&format!(" | others={}", others.join(";")));
            }
            line
        }
        Status::Refused(path, why) => format!("PROFILE refused {} | {}", field(&why), field(&path.display().to_string())),
        Status::NotLoaded(searched) => {
            let mut searched: Vec<String> = searched.iter().map(|d| field(&d.display().to_string())).collect();
            if victory_profile::turned_off() {
                searched.push("nowhere (VICTORY_TITLE_PROFILE=off)".into());
            }
            format!("PROFILE not-loaded | searched={} | bcpack={}", searched.join(";"), bcpack_found(false))
        }
    }
}

/// The run's profile state in one line, for the log whatever its filter:
/// `PROFILE loaded <file> | groups=<a,b> | roles=<n>/<N> | profile_blake3=<16 hex> | bcpack=ok|missing`
/// (and ` | exe=differs`), or `PROFILE not-loaded | bcpack=ok|missing`. After
/// [`load`]. `<N>` is [`victory_profile::LOAD_BEARING_ROLES`]: the roles the
/// engine reads at run time, which an install of this build checks.
pub(crate) fn run_line(bcpack: bool) -> String {
    let bcpack = if bcpack { "ok" } else { "missing" };
    match victory_profile::get() {
        Some(p) => format!(
            "PROFILE loaded {} | groups={} | roles={}/{} | profile_blake3={} | bcpack={bcpack}{}",
            field(&p.file().display().to_string()),
            p.group_names().join(","),
            victory_profile::named_load_bearing(p),
            victory_profile::LOAD_BEARING_ROLES.len(),
            &victory_profile::hex_of(p.digest())[..16],
            if p.exe_differs() { " | exe=differs" } else { "" }
        ),
        None => format!("PROFILE not-loaded | bcpack={bcpack}"),
    }
}

/// The profile file the player picked: itself, or for a table file picked
/// by mistake, the profile beside it.
fn picked_profile(chosen: &Path) -> PathBuf {
    let is_toml = chosen.extension().is_some_and(|e| e.eq_ignore_ascii_case("toml"));
    if is_toml {
        return chosen.to_path_buf();
    }
    let Some(dir) = chosen.parent() else { return chosen.to_path_buf() };
    let mut beside: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|rd| rd.flatten().map(|e| e.path()).collect())
        .unwrap_or_default();
    beside.retain(|p| {
        let n = p.file_name().map(|n| n.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
        n.starts_with("profile") && n.ends_with(".toml")
    });
    beside.sort_by_key(|p| (p.file_name().is_none_or(|n| !n.eq_ignore_ascii_case(victory_profile::FILE)), p.clone()));
    beside.into_iter().next().unwrap_or_else(|| chosen.to_path_buf())
}

/// Installs the profile `chosen` for the executable hashing to `hash`, with
/// a BCPack table file beside it that the profile does not name (copied as
/// `bcpack-tables.bin`). A profile that names no shader for a role an install
/// refuses to leave empty is refused, or with `allow_empty_roles` installed
/// anyway; the roles it leaves empty (both lists) are returned.
///
/// Both files go into the same new folder before it is swapped into place (see
/// [`victory_profile::install_file_then`]): the previous order wrote the
/// profile first and this file after, so a run could find one download's
/// profile beside another's table.
fn install(
    chosen: &Path,
    hash: &[u8; 32],
    allow_empty_roles: bool,
) -> Result<(PathBuf, Vec<(&'static str, &'static str)>), victory_profile::Refused> {
    let into = victory_profile::installed_place(hash)
        .ok_or_else(|| victory_profile::Refused::Unreadable("LOCALAPPDATA is not set".into()))?;
    let chosen = picked_profile(chosen);
    victory_profile::install_file_then_with(&chosen, hash, &into, allow_empty_roles, |staged, text| {
        let names_bcpack = Profile::parse_with(text, staged, hash, true).ok().is_some_and(|p| p.table_entry("bcpack").is_some());
        if names_bcpack {
            return Ok(());
        }
        let Some(from) = chosen.parent() else { return Ok(()) };
        for path in bcpack_files(from) {
            if let Ok(bytes) = bcpack_bytes(&path) {
                return std::fs::write(staged.join(BCPACK_FILE), bytes)
                    .map_err(|e| victory_profile::Refused::Table(format!("{}: {e}", staged.display())));
            }
        }
        Ok(())
    })
}

/// `victory title-profile status|install`, for the launcher: one `PROFILE`
/// line each ([`status_line`]).
pub(crate) fn command(action: crate::ProfileAction) -> anyhow::Result<()> {
    let hashed = |given: &Path| -> anyhow::Result<(PathBuf, [u8; 32])> {
        let exe = executable(given)?;
        let hash = exe_hash(&exe).map_err(|e| anyhow::anyhow!("{}: {e}", exe.display()))?;
        Ok((exe, hash))
    };
    match action {
        crate::ProfileAction::Status { exe } => match hashed(&exe) {
            Ok((exe, hash)) => println!("{}", status_line(&exe, &hash)),
            Err(e) => println!("PROFILE refused {} | {}", field(&format!("the title's executable: {e}")), field(&exe.display().to_string())),
        },
        crate::ProfileAction::Install { profile, exe, allow_empty_roles } => {
            let (exe, hash) = hashed(&exe)?;
            match install(&profile, &hash, allow_empty_roles) {
                Ok((_, empty)) => {
                    for (role, why) in &empty {
                        println!("role {role} is empty: {why}");
                    }
                    println!("{}", status_line(&exe, &hash));
                }
                Err(victory_profile::Refused::EmptyRoles { refused, reported }) => {
                    for (role, why) in refused.iter().chain(reported.iter()) {
                        println!("role {role} is empty: {why}");
                    }
                    let refused = victory_profile::Refused::EmptyRoles { refused, reported };
                    println!("PROFILE refused {} | {}", field(&refused.to_string()), field(&profile.display().to_string()));
                    anyhow::bail!("nothing was installed: {refused}");
                }
                Err(e) => {
                    println!("PROFILE refused {} | {}", field(&e.to_string()), field(&profile.display().to_string()));
                    anyhow::bail!("nothing was installed: {e}");
                }
            }
        }
        #[cfg(windows)]
        crate::ProfileAction::Pipelines { out } => pipelines_table(&out)?,
    }
    Ok(())
}

/// `title-profile pipelines <out>`: the record as a profile's `pipelines`
/// table (`known::list`), the pipelines runs drew with first.
#[cfg(windows)]
fn pipelines_table(out: &Path) -> anyhow::Result<()> {
    let dir = victory_core::Config::load()?.cache_subdir("shaders")?.with_file_name("pipelines");
    let mut first = std::collections::HashSet::new();
    for file in ["early-pipelines-runs.txt", "early-pipelines.txt"] {
        let text = std::fs::read_to_string(dir.join(file)).unwrap_or_default();
        first.extend(text.lines().filter_map(|l| l.split_whitespace().next()).map(str::to_owned));
    }
    let (bytes, n, drawn) = victory_hle::known_pipelines::list(&dir, &first);
    anyhow::ensure!(n > 0, "no pipelines whose shaders it holds in the record in {}", dir.display());
    std::fs::write(out, &bytes)?;
    let name = out.file_name().map_or_else(|| out.display().to_string(), |n| n.to_string_lossy().into_owned());
    println!("{n} pipelines ({drawn} drawn with first), {} bytes, written to {}", bytes.len(), out.display());
    println!("[[table]]\nname = \"pipelines\"\nfile = \"{name}\"\nblake3 = \"{}\"", blake3::hash(&bytes).to_hex());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A folder given in place of the executable: the profile beside the
    /// executable in it is found, and checked against that executable.
    #[test]
    fn a_folder_finds_the_profile_of_the_executable_in_it() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("game.exe");
        std::fs::write(&exe, b"made-up executable bytes").unwrap();
        let hash = blake3::hash(b"made-up executable bytes");
        std::fs::write(dir.path().join(victory_profile::FILE), format!("format = 1\n[image]\nblake3 = \"{}\"\n", hash.to_hex())).unwrap();
        assert_eq!(hash_file(&exe).unwrap(), *hash.as_bytes());
        let found = profile_for(dir.path()).expect("the profile beside the executable");
        assert_eq!(found.image(), hash.as_bytes());
        assert!(!found.exe_differs());
        // Another executable's bytes: used without its groups (with the
        // default switches), or refused.
        std::fs::write(&exe, b"other bytes").unwrap();
        if std::env::var_os("VICTORY_TITLE_PROFILE_DIR").is_none() && std::env::var_os("VICTORY_PROFILE_ANY_EXE").is_none() {
            assert!(profile_for(dir.path()).is_some_and(|p| p.exe_differs()));
        }
    }

    #[test]
    fn the_status_line_is_one_tagged_line() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("game.exe");
        std::fs::write(&exe, b"made-up executable bytes").unwrap();
        let hash = *blake3::hash(b"made-up executable bytes").as_bytes();
        if std::env::var_os("VICTORY_TITLE_PROFILE_DIR").is_some() || std::env::var_os("VICTORY_BCPACK_TABLES").is_some() {
            return;
        }
        let none = status_line(&exe, &hash);
        assert!(none.starts_with("PROFILE not-loaded | searched=") && none.ends_with(" | bcpack=missing"), "{none}");
        assert!(none.contains(&dir.path().display().to_string()), "{none}");
        let table = b"made-up table";
        std::fs::write(dir.path().join("t.bin"), table).unwrap();
        std::fs::write(
            dir.path().join(victory_profile::FILE),
            format!(
                "format = 1\n[image]\nblake3 = \"{}\"\n[[shader]]\nrole = \"bake\"\nhash = \"0123456789abcdef\"\n[[table]]\nname = \"extra\"\nfile = \"t.bin\"\nblake3 = \"{}\"\n",
                victory_profile::hex_of(&hash),
                blake3::hash(table).to_hex()
            ),
        )
        .unwrap();
        let loaded = status_line(&exe, &hash);
        let want = format!(
            "PROFILE loaded {} | groups= | tables=ok | roles=1/{} | bcpack=missing | file={}",
            dir.path().display(),
            victory_profile::LOAD_BEARING_ROLES.len(),
            dir.path().join(victory_profile::FILE).display()
        );
        assert_eq!(loaded, want);
        std::fs::remove_file(dir.path().join("t.bin")).unwrap();
        assert!(status_line(&exe, &hash).contains(" | tables=missing:extra | "));
        // A table file over the cap is named with its reason, in the same
        // `tables=` field the launcher reads.
        let big = dir.path().join("p.bin");
        std::fs::File::create(&big).unwrap().set_len(victory_profile::MAX_TABLE_SIZE + 1).unwrap();
        std::fs::write(
            dir.path().join(victory_profile::FILE),
            format!(
                "format = 1\n[image]\nblake3 = \"{}\"\n[[table]]\nname = \"pipelines\"\nfile = \"p.bin\"\nblake3 = \"{}\"\n",
                victory_profile::hex_of(&hash),
                victory_profile::hex_of(&[0u8; 32])
            ),
        )
        .unwrap();
        let over = status_line(&exe, &hash);
        assert!(over.contains("| tables=missing:pipelines(over-cap) |"), "{over}");
        std::fs::remove_file(&big).unwrap();
        std::fs::write(dir.path().join(victory_profile::FILE), "format = 1\n[image\n").unwrap();
        let refused = status_line(&exe, &hash);
        assert!(refused.starts_with("PROFILE refused ") && refused.lines().count() == 1, "{refused}");
    }

    #[test]
    fn the_run_line_counts_the_roles_the_engine_reads_at_run_time() {
        // Every role the engine reads at run time, named: the line counts the
        // profile against that list, not against every role the engine knows.
        let text = format!(
            "format = 1\n[image]\nblake3 = \"{}\"\n{}",
            victory_profile::hex_of(&[1u8; 32]),
            victory_profile::LOAD_BEARING_ROLES
                .iter()
                .enumerate()
                .map(|(i, (role, _))| {
                    if role.starts_with("ambient.") || *role == "rt_resolve" || *role == "probe_ray_activation" {
                        format!("[[shader]]\nrole = \"{role}\"\nname_len = 12\nname_fnv = \"{i:016x}\"\n")
                    } else {
                        format!("[[shader]]\nrole = \"{role}\"\nhash = \"{i:016x}\"\n")
                    }
                })
                .collect::<String>()
        );
        let profile = Profile::parse(&text, Path::new("."), &[1u8; 32]).unwrap();
        victory_profile::install(Some(profile));
        let line = run_line(true);
        // The denominator is a literal here: both role lists, 12 + 2. A list
        // that lost or gained a role must fail this, not follow itself.
        assert!(line.contains("roles=14/14"), "{line}");
        assert!(line.contains("profile_blake3=") && line.ends_with(" | bcpack=ok"), "{line}");
        assert!(victory_profile::empty_load_bearing(victory_profile::get().unwrap()).is_empty(), "{line}");
    }

    #[test]
    fn a_hash_handed_down_is_used_only_for_the_same_unchanged_file() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("game.exe");
        std::fs::write(&exe, b"made-up executable bytes").unwrap();
        // Nothing handed down (the tests run without the variables): hashed.
        if std::env::var_os("VICTORY_TITLE_EXE").is_none() {
            assert!(handed_down(&exe).is_none());
            assert_eq!(exe_hash(&exe).unwrap(), *blake3::hash(b"made-up executable bytes").as_bytes());
        }
        assert!(stamp(&exe).is_some_and(|s| s.starts_with("24:")));
    }

    #[test]
    fn a_bcpack_table_file_of_another_size_is_refused_before_it_is_read() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("bcpack-tables.bin");
        // One byte over: refused from its metadata, with the size it should
        // have, and never read (a multi-GB file beside the executable is this).
        std::fs::write(&path, vec![0u8; TABLES_SIZE + 1]).unwrap();
        let err = bcpack_bytes(&path).unwrap_err();
        assert!(err.contains(&TABLES_SIZE.to_string()), "{err}");
        // Of the right size but not a table file: the parse refuses it.
        std::fs::write(&path, vec![0u8; TABLES_SIZE]).unwrap();
        assert!(bcpack_bytes(&path).is_err());
        // A folder under the name is not a plain file.
        let folder = dir.path().join("bcpack-folder.bin");
        std::fs::create_dir(&folder).unwrap();
        assert!(bcpack_bytes(&folder).is_err());
    }

    #[test]
    fn a_table_file_picked_by_mistake_installs_the_profile_beside_it() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("bcpack-tables.bin"), b"x").unwrap();
        std::fs::write(dir.path().join("profile (1).toml"), b"x").unwrap();
        assert_eq!(picked_profile(&dir.path().join("bcpack-tables.bin")), dir.path().join("profile (1).toml"));
        std::fs::write(dir.path().join("profile.toml"), b"x").unwrap();
        assert_eq!(picked_profile(&dir.path().join("bcpack-tables.bin")), dir.path().join("profile.toml"));
        assert_eq!(picked_profile(&dir.path().join("mine.toml")), dir.path().join("mine.toml"));
    }
}
