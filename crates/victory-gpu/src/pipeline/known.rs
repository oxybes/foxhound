//! Every pipeline the title has ever created, kept on disk
//! (`VICTORY_PIPELINE_BOOK=1`), and their host pipelines made ahead of a run
//! (`victory warm`), so that the driver's own cache on disk has them before
//! a draw asks for one.
//!
//! The title creates 84,000 pipelines while it loads and draws with some
//! 2,000 of them; which ones is known from earlier runs (`library`), and
//! those are made during loading. One met for the first time (a place never
//! seen, or everything after a change of the translator or of the driver) is
//! compiled when a draw wants it. Making all of them in the running title
//! (`VICTORY_EARLY_ALL=1`) ended it inside the driver's compiler; made here,
//! a compiler that crashes or hangs ends a child process, costs that pipeline
//! alone and is named in `warm-bad.txt`.
//!
//! Two files beside the library, both only ever added to (a torn end is cut
//! off): `known-shaders.bin` (stage, hash, length, container) and
//! `known-pipelines.bin` (length, then the key, the shaders' stages and
//! hashes, and the graphics state). They hold the title's own code: they stay
//! in the cache folder.
//!
//! A first start has no record, so its pipelines were all compiled while it
//! drew. A title profile may list them instead (its `pipelines` table, which
//! [`list`] writes): entries as `known-pipelines.bin` has them, without the
//! containers. [`Seed`] adds the listed entries the record lacks, their
//! containers read from the game's own files, and `victory warm` then makes
//! them before the first start as it makes those of earlier runs.

use std::collections::{HashMap, HashSet};
use std::ffi::CString;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::PCSTR;

use super::Shader;
use super::host::{GraphicsState, HostPipeline};

const SHADERS: &str = "known-shaders.bin";
const PIPELINES: &str = "known-pipelines.bin";
/// Stages by their number in the files.
const STAGES: [&str; 8] =
    ["vertex", "pixel", "domain", "hull", "geometry", "compute", "amplification", "mesh"];

/// The most bytes a list of pipelines may be (256 MiB, some four times the
/// ~50 MB the title's own list takes): a profile's `pipelines` table or the
/// file `VICTORY_PIPELINE_LIST` names larger than this is refused before it
/// is read, not allocated whole and walked entry by entry. A table of another
/// title, or a stray large file named by mistake, is not this title's list.
pub const MAX_LIST: usize = 256 << 20;

/// The list of pipelines `path` holds, refused unless it is a plain file of
/// at most [`MAX_LIST`] bytes: its size comes from the metadata, so a large
/// file is not read to find out it is not a list.
pub fn read_list(path: &Path) -> std::io::Result<Vec<u8>> {
    let meta = std::fs::metadata(path)?;
    if !meta.is_file() {
        return Err(std::io::Error::other(format!("{} is not a plain file", path.display())));
    }
    if meta.len() > MAX_LIST as u64 {
        return Err(std::io::Error::other(format!(
            "{} is {} bytes, more than the {MAX_LIST} a list of pipelines may be",
            path.display(),
            meta.len()
        )));
    }
    std::fs::read(path)
}

/// `VICTORY_PIPELINE_BOOK=1`: the pipelines the title creates are kept.
fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VICTORY_PIPELINE_BOOK").is_some_and(|v| v == "1"))
}

struct Book {
    dir: PathBuf,
    keys: HashSet<[u8; 16]>,
    shaders: HashSet<[u8; 32]>,
    /// Not yet written: shaders, then pipelines.
    new: [Vec<u8>; 2],
    added: usize,
}

static BOOK: OnceLock<Option<Mutex<Book>>> = OnceLock::new();

fn book() -> Option<&'static Mutex<Book>> {
    BOOK.get_or_init(|| {
        let dir = super::library::folder().filter(|_| on())?;
        std::fs::create_dir_all(&dir).ok()?;
        let (keys, shaders) = open_record(&dir);
        tracing::info!(pipelines = keys.len(), shaders = shaders.len(), "title pipelines known from earlier runs");
        let spawned = std::thread::Builder::new().name("victory-known".into()).spawn(|| {
            loop {
                std::thread::sleep(std::time::Duration::from_secs(2));
                flush();
            }
        });
        spawned.ok()?;
        Some(Mutex::new(Book { dir, keys, shaders, new: Default::default(), added: 0 }))
    })
    .as_ref()
}

/// The keys and the shaders' hashes of the record in `dir`, a torn end of
/// either file cut off (so that what is added after it is read).
fn open_record(dir: &Path) -> (HashSet<[u8; 16]>, HashSet<[u8; 32]>) {
    let mut keys = HashSet::new();
    let mut shaders = HashSet::new();
    let ends = [
        walk_shaders(dir, |_, hash, _, _| {
            shaders.insert(hash);
        }),
        walk_pipelines(dir, |_, bytes| {
            keys.extend(bytes.first_chunk::<16>().copied());
        }),
    ];
    for (file, end) in [SHADERS, PIPELINES].iter().zip(ends) {
        let path = dir.join(file);
        if std::fs::metadata(&path).is_ok_and(|m| m.len() > end)
            && let Ok(f) = std::fs::OpenOptions::new().write(true).open(&path)
        {
            let _ = f.set_len(end);
        }
    }
    (keys, shaders)
}

/// The title created a pipeline.
pub(super) fn note(key: &str, shaders: &[Arc<Shader>], graphics: Option<&GraphicsState>) {
    let Some(book) = book() else { return };
    let mut id = [0u8; 16];
    for (at, b) in id.iter_mut().enumerate() {
        *b = key.get(2 * at..2 * at + 2).and_then(|x| u8::from_str_radix(x, 16).ok()).unwrap_or(0);
    }
    let mut book = book.lock().unwrap_or_else(|e| e.into_inner());
    if shaders.is_empty() || !book.keys.insert(id) {
        return;
    }
    let mut entry = id.to_vec();
    entry.push(shaders.len() as u8);
    for s in shaders {
        let hash = *blake3::hash(&s.container).as_bytes();
        let stage = STAGES.iter().position(|&x| x == s.stage).unwrap_or(0) as u8;
        entry.push(stage);
        entry.extend(hash);
        if book.shaders.insert(hash) {
            let new = &mut book.new[0];
            new.push(stage);
            new.extend(hash);
            new.extend((s.container.len() as u32).to_le_bytes());
            new.extend(&s.container);
        }
    }
    entry.push(u8::from(graphics.is_some()));
    if let Some(g) = graphics {
        g.put(&mut entry);
    }
    book.new[1].extend((entry.len() as u32).to_le_bytes());
    book.new[1].extend(entry);
    book.added += 1;
}

/// Writes what was noted.
fn flush() {
    let Some(Some(book)) = BOOK.get() else { return };
    let (dir, new, added) = {
        let mut book = book.lock().unwrap_or_else(|e| e.into_inner());
        if book.added == 0 {
            return;
        }
        (book.dir.clone(), std::mem::take(&mut book.new), std::mem::take(&mut book.added))
    };
    for (file, bytes) in [SHADERS, PIPELINES].iter().zip(&new) {
        let written = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(dir.join(file))
            .and_then(|mut f| f.write_all(bytes));
        if let Err(e) = written {
            tracing::warn!(error = %e, file, "title pipelines not written down");
            return;
        }
    }
    tracing::info!(pipelines = added, "title pipelines written down");
}

/// Calls `f` with each container's stage, hash, place and length; where the
/// last whole one ends.
fn walk_shaders(dir: &Path, mut f: impl FnMut(u8, [u8; 32], u64, u32)) -> u64 {
    let Ok(file) = std::fs::File::open(dir.join(SHADERS)) else { return 0 };
    let len = file.metadata().map_or(0, |m| m.len());
    let mut file = std::io::BufReader::new(file);
    let mut at = 0;
    let mut head = [0u8; 37];
    while file.read_exact(&mut head).is_ok() {
        let size = u32::from_le_bytes([head[33], head[34], head[35], head[36]]);
        if at + 37 + u64::from(size) > len || file.seek_relative(i64::from(size)).is_err() {
            break;
        }
        let mut hash = [0; 32];
        hash.copy_from_slice(&head[1..33]);
        f(head[0], hash, at + 37, size);
        at += 37 + u64::from(size);
    }
    at
}

/// Calls `f` with each pipeline's number and entry; where the last whole one
/// ends.
fn walk_pipelines(dir: &Path, f: impl FnMut(usize, &[u8])) -> u64 {
    walk_entries(&std::fs::read(dir.join(PIPELINES)).unwrap_or_default(), f) as u64
}

/// [`walk_pipelines`] over the file's bytes (or a title profile's list).
fn walk_entries(bytes: &[u8], mut f: impl FnMut(usize, &[u8])) -> usize {
    let (mut at, mut n) = (0, 0);
    while let Some(head) = bytes.get(at..at + 4) {
        let size = u32::from_le_bytes([head[0], head[1], head[2], head[3]]) as usize;
        let Some(entry) = bytes.get(at + 4..at + 4 + size) else { break };
        f(n, entry);
        (at, n) = (at + 4 + size, n + 1);
    }
    at
}

/// An entry's key and its shaders (stage, hash); `None` when it does not
/// read whole (no shader, a stage not known, a graphics state cut short).
fn entry_parts(entry: &[u8]) -> Option<([u8; 16], Vec<(u8, [u8; 32])>)> {
    let key = *entry.first_chunk::<16>()?;
    let (&count, mut rest) = entry.get(16..)?.split_first()?;
    let mut shaders = Vec::new();
    for _ in 0..count {
        let (head, after) = rest.split_first_chunk::<33>()?;
        rest = after;
        if usize::from(head[0]) >= STAGES.len() {
            return None;
        }
        let mut hash = [0; 32];
        hash.copy_from_slice(&head[1..]);
        shaders.push((head[0], hash));
    }
    let (&graphics, rest) = rest.split_first()?;
    if shaders.is_empty() || (graphics != 0 && GraphicsState::get(rest).is_none()) {
        return None;
    }
    Some((key, shaders))
}

/// The record in `dir` as a title profile's list of pipelines (its
/// `pipelines` table): every entry whose shaders the record holds, those
/// whose keys `first` has (the pipelines runs drew with) first, the others in
/// the order they were met. With how many, and how many of them came first.
pub fn list(dir: &Path, first: &HashSet<String>) -> (Vec<u8>, usize, usize) {
    let mut held = HashSet::new();
    walk_shaders(dir, |_, hash, _, _| {
        held.insert(hash);
    });
    let (mut early, mut rest) = (Vec::new(), Vec::new());
    let (mut n, mut drawn) = (0, 0);
    walk_pipelines(dir, |_, entry| {
        let Some((key, shaders)) = entry_parts(entry) else { return };
        if !shaders.iter().all(|(_, hash)| held.contains(hash)) {
            return;
        }
        let key: String = key.iter().map(|b| format!("{b:02x}")).collect();
        let into = if first.contains(&key) {
            drawn += 1;
            &mut early
        } else {
            &mut rest
        };
        into.extend((entry.len() as u32).to_le_bytes());
        into.extend(entry);
        n += 1;
    });
    early.extend(rest);
    (early, n, drawn)
}

/// What [`Seed::finish`] did with a list.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Seeded {
    /// Entries listed (once each).
    pub listed: usize,
    /// Of those, the record had already.
    pub there: usize,
    /// Added to the record.
    pub added: usize,
    /// Not added: a shader of theirs was not in the game's files.
    pub without_shaders: usize,
    /// Entries of the list that do not read (not counted as listed).
    pub malformed: usize,
}

/// A title profile's list of pipelines being added to the record in a
/// folder: the containers its entries need are looked for in the game's
/// files ([`Seed::wants`], [`Seed::add_shader`]), then the entries whose
/// shaders are all there are added ([`Seed::finish`]). Containers go in
/// first, so that an entry never names a shader the record lacks.
pub struct Seed {
    dir: PathBuf,
    /// The listed entries the record lacks, and their shaders.
    lacking: Vec<(Vec<u8>, Vec<[u8; 32]>)>,
    /// The shaders those need that the record does not hold, and their stage.
    wanted: HashMap<[u8; 32], u8>,
    /// Those of `wanted` written to the record.
    found: HashSet<[u8; 32]>,
    there: usize,
    malformed: usize,
    shaders: Option<std::fs::File>,
}

impl Seed {
    /// The list `list` against the record in `dir`. A list over [`MAX_LIST`]
    /// is refused rather than walked: it is not this title's list (the callers
    /// refuse one of that size before reading it, [`read_list`]).
    pub fn open(dir: &Path, list: &[u8]) -> std::io::Result<Seed> {
        if list.len() > MAX_LIST {
            return Err(std::io::Error::other(format!(
                "the list is {} bytes, more than the {MAX_LIST} a list of pipelines may be",
                list.len()
            )));
        }
        let (keys, held) = open_record(dir);
        let (mut lacking, mut wanted, mut there, mut malformed) = (Vec::new(), HashMap::new(), 0, 0);
        let mut listed = HashSet::new();
        walk_entries(list, |_, entry| match entry_parts(entry) {
            None => malformed += 1,
            // (Listed before.)
            Some((key, _)) if !listed.insert(key) => {}
            Some((key, _)) if keys.contains(&key) => there += 1,
            Some((_, shaders)) => {
                for &(stage, hash) in &shaders {
                    if !held.contains(&hash) {
                        wanted.insert(hash, stage);
                    }
                }
                lacking.push((entry.to_vec(), shaders.into_iter().map(|(_, hash)| hash).collect()));
            }
        });
        Ok(Seed { dir: dir.to_path_buf(), lacking, wanted, found: HashSet::new(), there, malformed, shaders: None })
    }

    /// How many shaders are looked for, and how many of them were found.
    pub fn shaders(&self) -> (usize, usize) {
        (self.wanted.len(), self.found.len())
    }

    /// Whether the container with this hash is looked for (and not found yet).
    pub fn wants(&self, hash: &[u8; 32]) -> bool {
        self.wanted.contains_key(hash) && !self.found.contains(hash)
    }

    /// Writes a container looked for to the record; `container` must hash
    /// to `hash`.
    pub fn add_shader(&mut self, hash: &[u8; 32], container: &[u8]) -> std::io::Result<()> {
        let Some(&stage) = self.wanted.get(hash) else { return Ok(()) };
        if self.found.contains(hash) {
            return Ok(());
        }
        let len = u32::try_from(container.len()).map_err(std::io::Error::other)?;
        let file = match &mut self.shaders {
            Some(f) => f,
            None => self
                .shaders
                .insert(std::fs::OpenOptions::new().create(true).append(true).open(self.dir.join(SHADERS))?),
        };
        let mut bytes = Vec::with_capacity(37 + container.len());
        bytes.push(stage);
        bytes.extend(hash);
        bytes.extend(len.to_le_bytes());
        bytes.extend(container);
        file.write_all(&bytes)?;
        self.found.insert(*hash);
        Ok(())
    }

    /// Adds the lacking entries whose shaders the record now holds.
    pub fn finish(self) -> std::io::Result<Seeded> {
        drop(self.shaders);
        let mut out = Vec::new();
        let (mut added, mut without_shaders) = (0, 0);
        for (entry, shaders) in &self.lacking {
            if shaders.iter().all(|h| !self.wanted.contains_key(h) || self.found.contains(h)) {
                out.extend((entry.len() as u32).to_le_bytes());
                out.extend(entry);
                added += 1;
            } else {
                without_shaders += 1;
            }
        }
        if !out.is_empty() {
            std::fs::OpenOptions::new().create(true).append(true).open(self.dir.join(PIPELINES))?.write_all(&out)?;
        }
        Ok(Seeded {
            listed: self.there + self.lacking.len(),
            there: self.there,
            added,
            without_shaders,
            malformed: self.malformed,
        })
    }
}

/// How many pipelines are known in `dir`.
pub fn count(dir: &Path) -> usize {
    let mut n = 0;
    walk_pipelines(dir, |_, _| n += 1);
    n
}

/// The key of each pipeline known in `dir`, as the early list has it.
pub fn keys(dir: &Path) -> Vec<String> {
    let mut all = Vec::new();
    walk_pipelines(dir, |_, e| {
        all.push(e.get(..16).unwrap_or_default().iter().map(|b| format!("{b:02x}")).collect());
    });
    all
}

/// What a driver's cached pipelines depend on besides the title's: the
/// translator with its settings, the driver, and the program that made them.
/// The driver keeps its cache per program path, so pipelines `victory warm`
/// made through victory.exe are not in the cache victory-diag.exe (or a copy in
/// another folder) reads: without the path, a diagnostics prepare found every
/// pipeline "made before", made none, and its start drew with thousands being
/// made (2026-12-02).
pub fn fingerprint() -> String {
    let mut h = blake3::Hasher::new();
    h.update(&crate::shader_cache::translation());
    if let Some(host) = crate::host::host() {
        h.update(&host.driver().to_le_bytes());
    }
    if let Ok(exe) = std::env::current_exe() {
        h.update(exe.to_string_lossy().to_lowercase().as_bytes());
    }
    h.update(&super::samplers::order());
    h.finalize().to_hex()[..16].to_owned()
}

/// The parts AMD's driver keeps its shader cache in for one executable's
/// file name: a process takes the first free part and keeps it; one more
/// process of the same file name gets a cache of its own that no later run
/// reads (measured upstream on an RX 9070 XT: a 21-process warm left 4.5 GB
/// in such caches, and 20 of 117 slow pipelines were compiled again at run
/// time, 0.2 to 3.9 s each). After ReVIctory 164990664 (zeex64),
/// GPL-3.0-or-later.
pub const DRIVER_CACHE_PARTS: usize = 10;

/// The other running processes with this program's file name (the driver's
/// cache parts are per file name).
pub fn others_of_this_executable() -> usize {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
    };
    let Some(name) = std::env::current_exe()
        .ok()
        .and_then(|p| Some(p.file_name()?.to_string_lossy().to_lowercase()))
    else {
        return 0;
    };
    let me = std::process::id();
    let mut n = 0;
    // SAFETY: a snapshot of ours, walked with a sized entry and closed.
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot == INVALID_HANDLE_VALUE {
            return 0;
        }
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;
        let mut more = Process32FirstW(snapshot, &mut entry) != 0;
        while more {
            let len = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(entry.szExeFile.len());
            if entry.th32ProcessID != me && String::from_utf16_lossy(&entry.szExeFile[..len]).to_lowercase() == name {
                n += 1;
            }
            more = Process32NextW(snapshot, &mut entry) != 0;
        }
        CloseHandle(snapshot);
    }
    n
}

/// The translations of earlier runs are in `dir` (the pipeline library is
/// not used: what is made here is the driver's to keep).
pub fn use_translations(dir: PathBuf) {
    crate::shader_cache::use_shader_cache(dir);
}

/// Makes the host pipelines of those of `which` (numbers in the file) and
/// lets each go again: the driver's cache on disk keeps them. `each` is told
/// the number before, and what came of it after: milliseconds and whether
/// there is one.
pub fn make(dir: &Path, which: &[usize], mut each: impl FnMut(usize, Option<(f64, bool)>)) {
    let mut places = HashMap::new();
    walk_shaders(dir, |stage, hash, at, len| {
        places.insert(hash, (stage, at, len));
    });
    let Ok(mut file) = std::fs::File::open(dir.join(SHADERS)) else { return };
    let wanted: HashSet<usize> = which.iter().copied().collect();
    let mut entries = HashMap::new();
    walk_pipelines(dir, |n, bytes| {
        if wanted.contains(&n) {
            entries.insert(n, bytes.to_vec());
        }
    });
    let mut read = |hash: &[u8; 32]| {
        let &(_, at, len) = places.get(hash)?;
        let mut bytes = vec![0; len as usize];
        file.seek(SeekFrom::Start(at)).ok()?;
        file.read_exact(&mut bytes).ok()?;
        Some(bytes)
    };
    for n in which {
        let Some(entry) = entries.get(n) else { continue };
        each(*n, None);
        let began = std::time::Instant::now();
        let made = parse(entry, &mut read)
            .and_then(|(shaders, g)| HostPipeline::new(&shaders, g.as_deref()))
            .is_some();
        each(*n, Some((began.elapsed().as_secs_f64() * 1e3, made)));
    }
}

#[allow(clippy::type_complexity)]
fn parse(
    entry: &[u8],
    read: &mut impl FnMut(&[u8; 32]) -> Option<Vec<u8>>,
) -> Option<(Vec<Arc<Shader>>, Option<Box<GraphicsState>>)> {
    let mut rest = entry.get(16..)?;
    let (&count, after) = rest.split_first()?;
    rest = after;
    let mut shaders = Vec::new();
    for _ in 0..count {
        let (head, after) = rest.split_first_chunk::<33>()?;
        rest = after;
        let mut hash = [0; 32];
        hash.copy_from_slice(&head[1..]);
        shaders.push(super::shader(STAGES.get(usize::from(head[0]))?, &read(&hash)?));
    }
    let (&graphics, rest) = rest.split_first()?;
    let g = match graphics {
        0 => None,
        _ => Some(Box::new(GraphicsState::get(rest)?)),
    };
    Some((shaders, g))
}

/// Calls `$f` with each number of a graphics state but its input elements',
/// as a place of 32 bits, in one order.
macro_rules! numbers {
    ($g:expr, $f:ident) => {{
        $f!($g.blend.AlphaToCoverageEnable.0);
        $f!($g.blend.IndependentBlendEnable.0);
        for t in &mut $g.blend.RenderTarget {
            $f!(t.BlendEnable.0);
            $f!(t.LogicOpEnable.0);
            $f!(t.SrcBlend.0);
            $f!(t.DestBlend.0);
            $f!(t.BlendOp.0);
            $f!(t.SrcBlendAlpha.0);
            $f!(t.DestBlendAlpha.0);
            $f!(t.BlendOpAlpha.0);
            $f!(t.LogicOp.0);
            $f!(t.RenderTargetWriteMask);
        }
        $f!($g.sample_mask);
        $f!($g.rasterizer.FillMode.0);
        $f!($g.rasterizer.CullMode.0);
        $f!($g.rasterizer.FrontCounterClockwise.0);
        $f!($g.rasterizer.DepthBias);
        $f!($g.rasterizer.DepthClipEnable.0);
        $f!($g.rasterizer.MultisampleEnable.0);
        $f!($g.rasterizer.AntialiasedLineEnable.0);
        $f!($g.rasterizer.ForcedSampleCount);
        $f!($g.rasterizer.ConservativeRaster.0);
        $f!($g.depth.DepthEnable.0);
        $f!($g.depth.DepthWriteMask.0);
        $f!($g.depth.DepthFunc.0);
        $f!($g.depth.StencilEnable.0);
        $f!($g.depth.StencilReadMask);
        $f!($g.depth.StencilWriteMask);
        for face in [&mut $g.depth.FrontFace, &mut $g.depth.BackFace] {
            $f!(face.StencilFailOp.0);
            $f!(face.StencilDepthFailOp.0);
            $f!(face.StencilPassOp.0);
            $f!(face.StencilFunc.0);
        }
        $f!($g.strip_cut.0);
        $f!($g.topology.0);
        $f!($g.targets.NumRenderTargets);
        for format in &mut $g.targets.RTFormats {
            $f!(format.0);
        }
        $f!($g.depth_format.0);
        $f!($g.samples.Count);
        $f!($g.samples.Quality);
    }};
}

impl GraphicsState {
    /// The state as bytes.
    fn put(&self, out: &mut Vec<u8>) {
        out.push(u8::from(self.depth_bounds));
        for f in [self.rasterizer.DepthBiasClamp, self.rasterizer.SlopeScaledDepthBias] {
            out.extend(f.to_le_bytes());
        }
        let mut plain = GraphicsState {
            blend: self.blend,
            sample_mask: self.sample_mask,
            rasterizer: self.rasterizer,
            depth: self.depth,
            strip_cut: self.strip_cut,
            topology: self.topology,
            targets: self.targets,
            depth_format: self.depth_format,
            samples: self.samples,
            ..Default::default()
        };
        macro_rules! write {
            ($x:expr) => {
                out.extend(($x as u32).to_le_bytes())
            };
        }
        numbers!(plain, write);
        out.push(self.inputs.len() as u8);
        for (e, name) in self.inputs.iter().zip(&self.names) {
            let name = name.as_bytes();
            out.push(name.len() as u8);
            out.extend(name);
            for v in [
                e.SemanticIndex,
                e.Format.0 as u32,
                e.InputSlot,
                e.AlignedByteOffset,
                e.InputSlotClass.0 as u32,
                e.InstanceDataStepRate,
            ] {
                out.extend(v.to_le_bytes());
            }
        }
    }

    fn get(bytes: &[u8]) -> Option<GraphicsState> {
        let mut g = GraphicsState::default();
        let (&bounds, mut rest) = bytes.split_first()?;
        g.depth_bounds = bounds != 0;
        let mut next = || {
            let (head, after) = rest.split_first_chunk::<4>()?;
            rest = after;
            Some(u32::from_le_bytes(*head))
        };
        g.rasterizer.DepthBiasClamp = f32::from_bits(next()?);
        g.rasterizer.SlopeScaledDepthBias = f32::from_bits(next()?);
        macro_rules! read {
            ($x:expr) => {
                $x = next()? as _
            };
        }
        numbers!(g, read);
        let (&count, mut rest) = rest.split_first()?;
        let mut elements = Vec::new();
        for _ in 0..count {
            let (&len, after) = rest.split_first()?;
            let (name, after) = after.split_at_checked(usize::from(len))?;
            let (numbers, after) = after.split_first_chunk::<24>()?;
            rest = after;
            let mut v = [0u32; 6];
            for (v, b) in v.iter_mut().zip(numbers.chunks_exact(4)) {
                *v = u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
            }
            elements.push((CString::new(name).ok()?, v));
        }
        g.names = elements.iter().map(|e| e.0.clone()).collect();
        g.inputs = g
            .names
            .iter()
            .zip(&elements)
            .map(|(name, (_, v))| D3D12_INPUT_ELEMENT_DESC {
                SemanticName: PCSTR(name.as_ptr().cast()),
                SemanticIndex: v[0],
                Format: DXGI_FORMAT(v[1] as i32),
                InputSlot: v[2],
                AlignedByteOffset: v[3],
                InputSlotClass: D3D12_INPUT_CLASSIFICATION(v[4] as i32),
                InstanceDataStepRate: v[5],
            })
            .collect();
        Some(g)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_state_comes_back_as_it_was() {
        let mut g = GraphicsState { sample_mask: 7, depth_bounds: true, ..Default::default() };
        g.rasterizer.DepthBias = -3;
        g.rasterizer.SlopeScaledDepthBias = 1.25;
        g.blend.RenderTarget[3].RenderTargetWriteMask = 5;
        g.depth.StencilReadMask = 9;
        g.targets.NumRenderTargets = 2;
        g.targets.RTFormats[1] = DXGI_FORMAT_R8_UNORM;
        g.depth_format = DXGI_FORMAT_D32_FLOAT;
        g.names = vec![CString::new("POSITION").unwrap(), CString::new("T").unwrap()];
        g.inputs = g
            .names
            .iter()
            .enumerate()
            .map(|(n, name)| D3D12_INPUT_ELEMENT_DESC {
                SemanticName: PCSTR(name.as_ptr().cast()),
                SemanticIndex: n as u32,
                Format: DXGI_FORMAT_R32G32_FLOAT,
                InputSlot: 2,
                AlignedByteOffset: D3D12_APPEND_ALIGNED_ELEMENT,
                InputSlotClass: D3D12_INPUT_CLASSIFICATION_PER_INSTANCE_DATA,
                InstanceDataStepRate: 4,
            })
            .collect();
        let mut bytes = Vec::new();
        g.put(&mut bytes);
        let back = GraphicsState::get(&bytes).expect("whole");
        assert_eq!(back.describe(), g.describe());
        assert!(GraphicsState::get(&bytes[..bytes.len() - 1]).is_none());
        assert!(GraphicsState::get(&bytes[..9]).is_none());
    }

    /// A compute pipeline's entry: its key's first byte and its shaders' (stage 5).
    fn compute(key: u8, shaders: &[u8]) -> Vec<u8> {
        let mut e = vec![key; 16];
        e.push(shaders.len() as u8);
        for &s in shaders {
            e.push(5);
            e.extend([s; 32]);
        }
        e.push(0);
        let mut out = (e.len() as u32).to_le_bytes().to_vec();
        out.extend(e);
        out
    }

    fn container(n: u8) -> Vec<u8> {
        vec![n; 3 + usize::from(n)]
    }

    /// A list against a record: what the record has stays, what the game's
    /// files hold is added with its containers, what they lack is not, and a
    /// malformed entry is counted apart.
    #[test]
    fn a_list_adds_what_the_record_lacks() {
        let dir = tempfile::tempdir().unwrap();
        // The record: pipeline 1 with shader 10.
        let mut shaders = vec![5u8];
        shaders.extend([10; 32]);
        shaders.extend((container(10).len() as u32).to_le_bytes());
        shaders.extend(container(10));
        std::fs::write(dir.path().join(SHADERS), &shaders).unwrap();
        std::fs::write(dir.path().join(PIPELINES), compute(1, &[10])).unwrap();
        // The list: 1 again, 2 (10 and 11), 3 (12, not in the files), 2 again, one cut short.
        let mut list = [compute(1, &[10]), compute(2, &[10, 11]), compute(3, &[12]), compute(2, &[10, 11])].concat();
        list.extend(4u32.to_le_bytes());
        list.extend([7u8; 4]);
        let mut seed = Seed::open(dir.path(), &list).unwrap();
        assert_eq!(seed.shaders(), (2, 0));
        assert!(seed.wants(&[11; 32]) && seed.wants(&[12; 32]) && !seed.wants(&[10; 32]));
        seed.add_shader(&[11; 32], &container(11)).unwrap();
        seed.add_shader(&[11; 32], &container(11)).unwrap();
        seed.add_shader(&[13; 32], &container(13)).unwrap();
        assert!(!seed.wants(&[11; 32]));
        assert_eq!(
            seed.finish().unwrap(),
            Seeded { listed: 3, there: 1, added: 1, without_shaders: 1, malformed: 1 }
        );
        assert_eq!(keys(dir.path()), ["01".repeat(16), "02".repeat(16)]);
        let mut held = Vec::new();
        walk_shaders(dir.path(), |_, hash, _, len| held.push((hash[0], len)));
        assert_eq!(held, [(10, 13), (11, 14)]);
        // Made from the record, its shaders read back.
        let entries: Vec<Vec<u8>> = {
            let mut all = Vec::new();
            walk_pipelines(dir.path(), |_, e| all.push(e.to_vec()));
            all
        };
        assert_eq!(entry_parts(&entries[1]).unwrap().1, [(5, [10; 32]), (5, [11; 32])]);
        // Again: everything there.
        let seed = Seed::open(dir.path(), &list).unwrap();
        assert_eq!(seed.shaders(), (1, 0));
        assert_eq!(seed.finish().unwrap(), Seeded { listed: 3, there: 2, added: 0, without_shaders: 1, malformed: 1 });
    }

    /// The list made from a record: entries whose shaders it holds, the
    /// pipelines runs drew with first.
    #[test]
    fn the_list_puts_the_drawn_first() {
        let dir = tempfile::tempdir().unwrap();
        let mut shaders = Vec::new();
        for n in [10u8, 11] {
            shaders.push(5);
            shaders.extend([n; 32]);
            shaders.extend((container(n).len() as u32).to_le_bytes());
            shaders.extend(container(n));
        }
        std::fs::write(dir.path().join(SHADERS), &shaders).unwrap();
        let record = [compute(1, &[10]), compute(2, &[11]), compute(3, &[12]), compute(4, &[10, 11])].concat();
        std::fs::write(dir.path().join(PIPELINES), &record).unwrap();
        let first: HashSet<String> = ["04".repeat(16), "03".repeat(16)].into_iter().collect();
        let (list, n, drawn) = list(dir.path(), &first);
        assert_eq!((n, drawn), (3, 1));
        let mut order = Vec::new();
        walk_entries(&list, |_, e| order.push(e[0]));
        assert_eq!(order, [4, 1, 2]);
    }

    #[test]
    fn a_list_over_the_cap_is_refused_before_it_is_read_or_walked() {
        let dir = tempfile::tempdir().unwrap();
        // A sparse file one byte over the cap: its size alone refuses it,
        // and with the number it has and the cap.
        let path = dir.path().join("list.bin");
        std::fs::File::create(&path).unwrap().set_len(MAX_LIST as u64 + 1).unwrap();
        let why = read_list(&path).unwrap_err().to_string();
        assert!(why.contains("more than") && why.contains(&MAX_LIST.to_string()), "{why}");
        // A folder under the name is not a list either.
        let folder = dir.path().join("folder.bin");
        std::fs::create_dir(&folder).unwrap();
        assert!(read_list(&folder).is_err());
        // A slice over the cap is refused by `Seed::open` itself, before any
        // entry is walked.
        let big = vec![0u8; MAX_LIST + 1];
        let why = match Seed::open(dir.path(), &big) {
            Ok(_) => panic!("a list over the cap was accepted"),
            Err(e) => e.to_string(),
        };
        assert!(why.contains("more than") && why.contains(&MAX_LIST.to_string()), "{why}");
    }

    #[test]
    fn a_torn_end_is_not_read() {
        let dir = std::env::temp_dir().join(format!("victory-known-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut bytes = Vec::new();
        for n in 0..3u8 {
            bytes.extend(20u32.to_le_bytes());
            bytes.extend([n; 20]);
        }
        std::fs::write(dir.join(PIPELINES), &bytes[..bytes.len() - 5]).unwrap();
        assert_eq!(count(&dir), 2);
        assert_eq!(keys(&dir)[1], "01".repeat(16));
        assert_eq!(walk_pipelines(&dir, |_, _| ()), 48);
        let mut shader = vec![5u8];
        shader.extend([9; 32]);
        shader.extend(4u32.to_le_bytes());
        shader.extend([1, 2, 3, 4]);
        let one = shader.len() as u64;
        shader.extend_from_slice(&shader.clone()[..20]);
        std::fs::write(dir.join(SHADERS), &shader).unwrap();
        let mut seen = Vec::new();
        assert_eq!(walk_shaders(&dir, |stage, hash, at, len| seen.push((stage, hash[0], at, len))), one);
        assert_eq!(seen, [(5, 9, 37, 4)]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
