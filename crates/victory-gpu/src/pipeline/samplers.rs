//! Static samplers made in one order in every process
//! (`VICTORY_SAMPLER_ORDER`, on unless `0`).
//!
//! NVIDIA's driver keeps the static samplers a process makes in a table of
//! its own, in the order it first meets each, and a compiled pipeline holds
//! its samplers' places in that table (`library::with_static_samplers`). Its
//! cache on disk finds a pipeline again only where those places are the
//! same. Our pipelines are made by several threads in the order the title
//! and the loading bar ask for them, so the places differed from run to run
//! and between the processes of `victory warm`:
//!
//! - our loading bar of 2026-11-28 (RTX 5060 Ti) compiled the same ~1,430
//!   pipelines with static samplers at every start: in 2.9 and 3.6 s in two
//!   runs, in about 22 s in three and in 59-104 s in six (14:44 2.9 s, the
//!   next start at 14:49 81.1 s), 413 ms of a worker for each the driver
//!   compiled;
//! - measured in VIctory-NVIDIA (trustno1-coder, RTX 4070 SUPER): 120
//!   pipelines took 13.6 s the first time, 0.6 s again in the same order
//!   and 2.5 s in the reverse order; the title started from a folder `victory
//!   warm` had filled made 15 pipelines a second for 13 s at every start.
//!
//! So every distinct static sampler goes into a list beside the pipeline
//! library ([`FILE`], one line each in the order first met, under a line
//! that names the list), and every process makes those of the list in its
//! order right after its device is made ([`prime`]), each in a root
//! signature of its own kept for the process's life: a sampler's place is
//! then its line in the list, whichever pipeline asks for it first. One met
//! later ([`know`], before a root signature with it is made) is added at the
//! end, by one process at a time, after what other processes added. The
//! title has some 28.
//!
//! The process follows the list as long as every static sampler it made was
//! made this way ([`ordered`]); its pipelines with static samplers may then
//! be kept in the pipeline library (`VICTORY_LIBRARY_ORDERED_SAMPLERS=1`,
//! `library::with_static_samplers`), named with the list's name.

use std::collections::HashSet;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Direct3D12::*;

/// The list, in the pipeline library's folder.
const FILE: &str = "static-samplers.txt";

/// The start of the list's first line, which names it ([`list_id`]).
const HEAD: &str = "# static samplers in the order every process makes them; list ";

/// A sampler as the device is given it: filter, the three address modes, the
/// LOD bias (bits), the anisotropy, the comparison, the border colour, the
/// least and the greatest LOD (bits). Register, space and visibility are not
/// the sampler's: the driver's table holds a sampler once for all of them.
type Words = [u32; 10];

static DIR: OnceLock<PathBuf> = OnceLock::new();

/// Those made in this process, for [`know`]'s answer without the file.
static SEEN: RwLock<Option<HashSet<Words>>> = RwLock::new(None);

/// What this process made, and how.
struct Made {
    known: HashSet<Words>,
    /// The root signatures that hold them: kept, so the driver keeps their
    /// places.
    _kept: Vec<ID3D12RootSignature>,
    /// The list's name, once read.
    id: Option<String>,
    /// Every sampler made so far was made in the list's order ([`ordered`]).
    followed: bool,
}

// SAFETY: D3D12 objects are free-threaded; the root signatures are only held.
unsafe impl Send for Made {}

static MADE: Mutex<Option<Made>> = Mutex::new(None);

/// Whether static samplers are made in the list's order.
pub(crate) fn on() -> bool {
    crate::toggled!("VICTORY_SAMPLER_ORDER")
}

/// The list is kept in `dir` (the pipeline library's folder) from now on;
/// the first folder given counts.
pub(crate) fn use_folder(dir: PathBuf) {
    let _ = DIR.set(dir);
}

/// Makes the list's samplers in its order: called right after the device is
/// made, before anything else can make a static sampler.
pub(crate) fn prime(device: &ID3D12Device) {
    if on() {
        let (made, listed) = sync(device, &[]);
        tracing::info!(made, listed, "static samplers made in the order of the cache's list (VICTORY_SAMPLER_ORDER=0: as met)");
    }
}

/// A root signature with `samplers` is about to be made: those this process
/// has not made yet are made first, in the list's order, the ones new to the
/// list added to it.
pub(crate) fn know(device: &ID3D12Device, samplers: &[D3D12_STATIC_SAMPLER_DESC]) {
    if samplers.is_empty() || !on() {
        return;
    }
    let words: Vec<Words> = samplers.iter().map(words).collect();
    {
        let seen = SEEN.read().unwrap_or_else(|e| e.into_inner());
        if seen.as_ref().is_some_and(|seen| words.iter().all(|w| seen.contains(w))) {
            return;
        }
    }
    sync(device, &words);
}

/// The list's name if this process has made every static sampler in the
/// list's order (with [`on`]); `None` otherwise, or before any was made.
pub(crate) fn ordered() -> Option<String> {
    if !on() {
        return None;
    }
    let made = MADE.lock().unwrap_or_else(|e| e.into_inner());
    made.as_ref().filter(|m| m.followed).and_then(|m| m.id.clone())
}

/// What the known pipelines' fingerprint adds (`known::fingerprint`):
/// pipelines `victory warm` made with the samplers in another order are not
/// the driver's to find again. The list's name, not its lines: a sampler
/// added at the end leaves the places of the others as they were.
pub(crate) fn scheme() -> Vec<u8> {
    if !on() {
        return Vec::new();
    }
    let mut bytes = b"static samplers in the list's order, made first\n".to_vec();
    let id = ordered().or_else(|| {
        let mut file = open_alone()?;
        let mut text = String::new();
        file.read_to_string(&mut text).ok()?;
        Some(list_id(&mut file, &text))
    });
    if let Some(id) = id {
        bytes.extend(id.as_bytes());
    }
    bytes
}

fn words(s: &D3D12_STATIC_SAMPLER_DESC) -> Words {
    [
        s.Filter.0 as u32,
        s.AddressU.0 as u32,
        s.AddressV.0 as u32,
        s.AddressW.0 as u32,
        s.MipLODBias.to_bits(),
        s.MaxAnisotropy,
        s.ComparisonFunc.0 as u32,
        s.BorderColor.0 as u32,
        s.MinLOD.to_bits(),
        s.MaxLOD.to_bits(),
    ]
}

fn line(w: &Words) -> String {
    w.iter().map(|v| format!("{v:x}")).collect::<Vec<_>>().join(" ")
}

fn parse(line: &str) -> Option<Words> {
    let mut words = [0u32; 10];
    let mut given = line.split_ascii_whitespace();
    for w in &mut words {
        *w = u32::from_str_radix(given.next()?, 16).ok()?;
    }
    given.next().is_none().then_some(words)
}

/// The list's name in `text` (its first line), if it has one.
fn id_in(text: &str) -> Option<&str> {
    text.lines().next()?.strip_prefix(HEAD).map(str::trim).filter(|id| !id.is_empty())
}

/// The list's name: from its first line, or, for a list without one (new,
/// or empty), a new one written there. A list with lines but no name is
/// named by them.
fn list_id(file: &mut std::fs::File, text: &str) -> String {
    if let Some(id) = id_in(text) {
        return id.to_owned();
    }
    if text.trim().is_empty() {
        let mut h = blake3::Hasher::new();
        h.update(&std::process::id().to_le_bytes());
        h.update(format!("{:?}", std::time::SystemTime::now()).as_bytes());
        let id = h.finalize().to_hex()[..16].to_owned();
        let written = file.set_len(0).and_then(|()| file.seek(SeekFrom::Start(0))).and_then(|_| writeln!(file, "{HEAD}{id}"));
        if let Err(e) = written {
            tracing::warn!(error = %e, "the list of static samplers was not named");
        }
        return id;
    }
    blake3::hash(text.lines().next().unwrap_or_default().as_bytes()).to_hex()[..16].to_owned()
}

/// What a process that made `known` does with the list's lines `listed` and
/// the samplers `mine` it is about to use: the ones to make, in this order,
/// and of them those to add to the list.
fn plan(listed: &[Words], known: &HashSet<Words>, mine: &[Words]) -> (Vec<Words>, Vec<Words>) {
    let mut make = Vec::new();
    let mut seen: HashSet<Words> = known.clone();
    for w in listed {
        if seen.insert(*w) {
            make.push(*w);
        }
    }
    let mut added = Vec::new();
    for w in mine {
        if seen.insert(*w) {
            make.push(*w);
            added.push(*w);
        }
    }
    (make, added)
}

/// The list's file, open for this process alone (others wait in their own
/// call of this), or `None` without a folder or after ten seconds.
fn open_alone() -> Option<std::fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    let dir = DIR.get()?;
    let _ = std::fs::create_dir_all(dir);
    let began = Instant::now();
    loop {
        match std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .share_mode(0)
            .open(dir.join(FILE))
        {
            Ok(file) => return Some(file),
            // (Another process has it open.)
            Err(_) if began.elapsed() < Duration::from_secs(10) => std::thread::sleep(Duration::from_millis(5)),
            Err(e) => {
                tracing::warn!(error = %e, "the list of static samplers could not be opened: their order is this process's own");
                return None;
            }
        }
    }
}

/// Makes what the list holds and this process has not made yet, in the
/// list's order, then those of `mine` the list does not hold (added to it).
/// How many this process has made in all, and how many the list holds.
fn sync(device: &ID3D12Device, mine: &[Words]) -> (usize, usize) {
    let mut made = MADE.lock().unwrap_or_else(|e| e.into_inner());
    let made = made.get_or_insert_with(|| Made { known: HashSet::new(), _kept: Vec::new(), id: None, followed: true });
    let mut file = open_alone();
    let mut text = String::new();
    if let Some(file) = &mut file
        && file.read_to_string(&mut text).is_err()
    {
        text.clear();
    }
    let listed: Vec<Words> = text.lines().filter_map(parse).collect();
    let (make, added) = plan(&listed, &made.known, mine);
    match &mut file {
        Some(file) => {
            let id = list_id(file, &text);
            // (Another list in place of the one this process followed: its
            // places are not the list's any more.)
            if made.id.as_ref().is_some_and(|was| *was != id) {
                made.followed = false;
            }
            made.id = Some(id);
        }
        None if !make.is_empty() => made.followed = false,
        None => {}
    }
    for w in &make {
        match root_with(device, w) {
            Ok(root) => {
                made._kept.push(root);
                made.known.insert(*w);
            }
            Err(e) => {
                // Not made now: made later where a pipeline needs it, out of order.
                made.followed = false;
                tracing::warn!(error = %e, sampler = line(w), "a static sampler of the list was refused");
            }
        }
    }
    if let Some(file) = &mut file
        && !added.is_empty()
    {
        let mut more: String = added.iter().map(|w| line(w) + "\n").collect();
        if !text.is_empty() && !text.ends_with('\n') {
            more.insert(0, '\n');
        }
        if let Err(e) = file.seek(SeekFrom::End(0)).and_then(|_| file.write_all(more.as_bytes())) {
            made.followed = false;
            tracing::warn!(error = %e, "the list of static samplers was not written");
        }
    }
    drop(file);
    let mut seen = SEEN.write().unwrap_or_else(|e| e.into_inner());
    seen.get_or_insert_default().extend(made.known.iter().copied());
    (made.known.len(), listed.len() + added.len())
}

/// A root signature with the one static sampler `w`.
fn root_with(device: &ID3D12Device, w: &Words) -> windows::core::Result<ID3D12RootSignature> {
    let sampler = D3D12_STATIC_SAMPLER_DESC {
        Filter: D3D12_FILTER(w[0] as i32),
        AddressU: D3D12_TEXTURE_ADDRESS_MODE(w[1] as i32),
        AddressV: D3D12_TEXTURE_ADDRESS_MODE(w[2] as i32),
        AddressW: D3D12_TEXTURE_ADDRESS_MODE(w[3] as i32),
        MipLODBias: f32::from_bits(w[4]),
        MaxAnisotropy: w[5],
        ComparisonFunc: D3D12_COMPARISON_FUNC(w[6] as i32),
        BorderColor: D3D12_STATIC_BORDER_COLOR(w[7] as i32),
        MinLOD: f32::from_bits(w[8]),
        MaxLOD: f32::from_bits(w[9]),
        ShaderRegister: 0,
        RegisterSpace: 0,
        ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
    };
    let desc = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
        Version: D3D_ROOT_SIGNATURE_VERSION_1_1,
        Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 {
            Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 { NumStaticSamplers: 1, pStaticSamplers: &sampler, ..Default::default() },
        },
    };
    // SAFETY: the description points at `sampler`, alive through the calls;
    // the blob is read in full before it is released.
    unsafe {
        let mut blob: Option<ID3DBlob> = None;
        D3D12SerializeVersionedRootSignature(&desc, &mut blob, None)?;
        let blob = blob.ok_or_else(windows::core::Error::empty)?;
        let bytes = std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
        device.CreateRootSignature(0, bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: Words = [0x15, 3, 3, 3, 0, 1, 1, 0, 0, 0x7f7f_ffff];
    const B: Words = [0x55, 1, 1, 1, 0, 16, 1, 0, 0, 0x7f7f_ffff];
    const C: Words = [0x95, 4, 4, 4, 0, 1, 2, 1, 0, 0x4140_0000];

    #[test]
    fn a_line_reads_back_as_its_sampler() {
        assert_eq!(parse(&line(&A)), Some(A));
        assert_eq!(parse("15 3 3"), None);
        assert_eq!(parse("15 3 3 3 0 1 1 0 0 41400000 7"), None);
        assert_eq!(parse(&format!("{HEAD}0123456789abcdef")), None, "the name is no sampler");
        assert_eq!(id_in(&format!("{HEAD}0123456789abcdef\n{}\n", line(&A))), Some("0123456789abcdef"));
        assert_eq!(id_in(&line(&A)), None);
    }

    /// The list's samplers come first, in its order, then this process's new
    /// ones, which are added; what the process made before is not made again.
    #[test]
    fn the_list_is_made_in_its_order_and_new_ones_go_at_its_end() {
        let none = HashSet::new();
        assert_eq!(plan(&[A, B], &none, &[]), (vec![A, B], vec![]));
        assert_eq!(plan(&[A, B], &none, &[C, A]), (vec![A, B, C], vec![C]));
        let made: HashSet<Words> = [A].into();
        assert_eq!(plan(&[A, B], &made, &[B]), (vec![B], vec![]));
        assert_eq!(plan(&[], &none, &[B, B, A]), (vec![B, A], vec![B, A]));
    }

    /// A new list is named on its first line, and keeps that name; a list
    /// with lines but no name is named by them, without being changed.
    #[test]
    fn a_list_is_named_once() {
        let dir = std::env::temp_dir().join(format!("victory-samplers-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(FILE);
        let mut file = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(true).open(&path).unwrap();
        let id = list_id(&mut file, "");
        drop(file);
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(id_in(&text), Some(id.as_str()), "{text}");
        let mut file = std::fs::OpenOptions::new().read(true).write(true).open(&path).unwrap();
        assert_eq!(list_id(&mut file, &text), id);
        let unnamed = format!("{}\n", line(&A));
        let mut file = std::fs::OpenOptions::new().read(true).write(true).truncate(true).open(&path).unwrap();
        file.write_all(unnamed.as_bytes()).unwrap();
        let named = list_id(&mut file, &unnamed);
        assert_eq!(named.len(), 16);
        drop(file);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), unnamed);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The device takes a sampler as the list writes it (GPU).
    #[test]
    fn a_listed_sampler_is_made() {
        let Some(host) = crate::host::host() else {
            return;
        };
        for w in [A, B, C] {
            assert!(root_with(&host.device, &w).is_ok(), "{}", line(&w));
        }
    }
}
