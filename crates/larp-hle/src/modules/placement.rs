//! Which of the host's processors the title runs on.
//!
//! The console is uniform: eight cores of one kind with two hardware
//! threads each, seven of them the title's, which are the fourteen
//! processors its masks count. The title places its threads by those
//! numbers with `SetThreadGroupAffinity`, its only placement call (the five
//! recording threads share 8 to 12). On the console that only keeps groups
//! of threads apart; it says nothing about which of a host's cores are the
//! better ones, and a host has kinds: cores with a larger shared cache, or
//! cores of a faster class.
//!
//! `LARP_CORES` says what is done:
//! - `fast`, the default: the threads that run the title are bound to the
//!   host's better cores ([`better`]), with the layer's threads that do a
//!   frame's work beside them, and the title's masks are not passed on: the
//!   host's scheduler spreads those threads over those cores. Every other
//!   thread runs on all the processors the process was started with, so
//!   that compiles and writes do not take processors from the title's
//!   threads while the others idle: the layer's pipeline workers, its
//!   writers and watchers, and the host libraries' threads (the host D3D12's,
//!   the card driver's, the host's thread pool). On hybrid CPUs with at least
//!   [`BG_MIN_CPUS`] lower-`EfficiencyClass` logical processors (e.g. Intel
//!   E-cores), the emulated console's heavy background units (`dstorage`
//!   decompression workers and the XMA audio decoder workers) are instead isolated to
//!   those lower-efficiency cores (`bg`), unless `LARP_BG_CORES=free` is set.
//!   The process itself is not bound: a thread's mask must lie inside its
//!   process's. A new thread starts with its process's mask, not its
//!   creator's (on Windows; Wine's server does the same), so each thread is
//!   bound by itself, before it runs anything of its own:
//!   - the title's main thread first thing (`spawn_main`'s start, [`title_thread`]);
//!   - every thread a title image creates: the title's `CreateThread` is
//!     this module's, which creates it suspended and binds it ([`CreateThread`]);
//!   - the layer's threads that run title code (the task queues' workers,
//!     delayed deliveries and completions, input callbacks, suspend
//!     routines) as each starts ([`title_thread`]);
//!   - the layer's frame threads as each starts (`larp_gpu::on_frame_thread`).
//!
//!   A mask a title image gives a thread with `SetThreadAffinityMask` (the
//!   video library's, for its own threads: one console processor) is not
//!   passed on either ([`SetThreadAffinityMask`]): it would take the thread
//!   off those cores, or put it on one processor of them.
//!
//!   A thread the card driver starts from the host's own side under Proton
//!   is not a Windows thread: it takes its creator's mask (Linux), which is
//!   all of the process's processors unless a bound thread created it. A host
//!   whose cores and L3 domains are all alike to the process binds nothing;
//!   a uniform-`EfficiencyClass` multi-CCD host still binds frame threads to
//!   one L3 domain while leaving background isolation (`bg`) disabled. Under
//!   Wine/Proton where all cores report a uniform `EfficiencyClass`, `bg`
//!   likewise remains `None`.
//! - `title`: the process is not bound, and a mask of console processors is
//!   translated: each console processor is one host core, taken in the
//!   host's order, and the thread may run on every hardware thread of the
//!   cores its mask names. (The call as it was put the five recording
//!   threads on two cores and a half on Windows, which numbers a core's two
//!   hardware threads next to each other: the other hardware thread of a
//!   recording thread's core busy for 76 to 84% of its running time, kernel
//!   traces.) A host that cannot give each console processor
//!   a core of its own gets no placement.
//! - `free`: nothing is bound and no mask is passed on.
#![allow(non_snake_case)]
// Title code calls this through its import table, passing pointers the real
// API would trust.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::ffi::c_void;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Mutex, OnceLock};

use crate::modules::files::host;
use crate::{HleModule, hle_export};

/// `GROUP_AFFINITY`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct GroupAffinity {
    mask: usize,
    group: u16,
    reserved: [u16; 3],
}

/// Processors the console gives a title, numbered from 0.
const CONSOLE_PROCESSORS: usize = 14;

/// Why the host has no core for each console processor.
#[derive(Clone, Copy)]
enum NoCores {
    /// The host would not describe its cores.
    NotTold,
    /// Its processors are in more than one group: a thread's mask names
    /// processors of one group only.
    Groups,
    /// It has this many cores of its fastest kind, fewer than the console
    /// has processors.
    Few(usize),
}

/// The host's cores of its fastest kind in the host's order, as the mask of
/// each core's processors: the first [`CONSOLE_PROCESSORS`] of them, one
/// for each console processor.
fn cores() -> &'static Result<[u64; CONSOLE_PROCESSORS], NoCores> {
    static CORES: OnceLock<Result<[u64; CONSOLE_PROCESSORS], NoCores>> = OnceLock::new();
    CORES.get_or_init(|| {
        let cores = host_cores();
        match &cores {
            Ok(cores) => tracing::info!(
                "thread placement: a console processor is a host core; console processors 0 to {} are the host's \
                 processors {}",
                CONSOLE_PROCESSORS - 1,
                cores.iter().map(|&core| listed(core)).collect::<Vec<_>>().join(", ")
            ),
            Err(why) => tracing::info!(
                "thread placement: the host has no core for each of the console's {CONSOLE_PROCESSORS} processors \
                 ({}); the title's placement of its threads is not passed on",
                match why {
                    NoCores::NotTold => "it would not describe its cores".to_owned(),
                    NoCores::Groups => "its processors are in more than one group".to_owned(),
                    NoCores::Few(cores) => format!("it has {cores} cores of its fastest kind"),
                }
            ),
        }
        cores
    })
}

/// `RelationProcessorCore`.
const CORE: u32 = 0;
/// `RelationCache`.
const CACHE: u32 = 2;

/// The host's description of itself by `relation`
/// (`GetLogicalProcessorInformationEx`): of each entry, its bytes.
fn described(relation: u32) -> Option<Vec<Vec<u8>>> {
    let describe = host!("kernel32.dll", "GetLogicalProcessorInformationEx": extern "system" fn(u32, *mut u8, *mut u32) -> i32);
    let mut len = 0u32;
    describe(relation, std::ptr::null_mut(), &mut len);
    // (In 8-byte words: the entries hold 8-byte masks.)
    let mut words = vec![0u64; (len as usize).div_ceil(8)];
    if len == 0 || describe(relation, words.as_mut_ptr().cast(), &mut len) == 0 {
        return None;
    }
    let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).take(len as usize).collect();
    let mut entries = Vec::new();
    let mut at = 0;
    while at + 8 <= bytes.len() {
        let size = word(&bytes, at + 4, 4) as usize;
        if size < 8 || at + size > bytes.len() {
            return None;
        }
        if word(&bytes, at, 4) as u32 == relation {
            entries.push(bytes[at..at + size].to_vec());
        }
        at += size;
    }
    Some(entries)
}

/// The `n` bytes of `bytes` at `at` as a number.
fn word(bytes: &[u8], at: usize, n: usize) -> u64 {
    bytes[at..at + n].iter().rev().fold(0u64, |v, &b| v << 8 | u64::from(b))
}

/// Parses `RelationProcessorCore` entries from `GetLogicalProcessorInformationEx`,
/// returning `(efficiency_class, mask)` per core only when every core lives in
/// processor group 0 (`group_count == 1 && group == 0`).
///
/// Multi-group hosts (>64 logical processors) return [`NoCores::Groups`] so
/// group-local `SetThreadAffinityMask` calls never silently ignore other groups.
fn parse_classed_cores(entries: &[Vec<u8>]) -> Result<Vec<(u8, u64)>, NoCores> {
    /// A `SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX` of a core with one group:
    /// relationship and size, flags, efficiency class, 20 reserved bytes,
    /// the group count at 30, the group's mask at 32 and its number at 40.
    const ENTRY: usize = 48;
    let mut found = Vec::with_capacity(entries.len());
    for entry in entries {
        if entry.len() < ENTRY {
            return Err(NoCores::NotTold);
        }
        if word(entry, 30, 2) != 1 || word(entry, 40, 2) != 0 {
            return Err(NoCores::Groups);
        }
        found.push((entry[9], word(entry, 32, 8)));
    }
    Ok(found)
}

/// The host's cores: of each, its efficiency class and its processors.
fn classed_cores() -> Result<Vec<(u8, u64)>, NoCores> {
    let entries = described(CORE).ok_or(NoCores::NotTold)?;
    parse_classed_cores(&entries)
}

/// The processors under the largest L3 cache(s), restricted to the fastest core class.
///
/// On symmetric multi-CCD CPUs, equally sized L3 domains would otherwise be
/// unioned and disable `fast` placement. Pick the lowest-numbered domain only
/// when it can provide all console processors; otherwise preserve the union.
fn largest_cache_mask(caches: &[(u64, u64)], fast: u64) -> u64 {
    let largest = caches
        .iter()
        .filter(|(_, mask)| *mask & fast != 0)
        .map(|(size, _)| *size)
        .max();
    let Some(largest) = largest else {
        return 0;
    };
    let mut masks: Vec<u64> = caches
        .iter()
        .filter(|(size, mask)| *size == largest && *mask & fast != 0)
        .map(|(_, mask)| *mask & fast)
        .collect();
    masks.sort_unstable();
    masks.dedup();
    masks.sort_unstable_by_key(|mask| mask.trailing_zeros());
    if masks.len() > 1
        && let Some(mask) = masks
            .iter()
            .copied()
            .find(|mask| mask.count_ones() >= CONSOLE_PROCESSORS as u32)
    {
        return mask;
    }
    masks.into_iter().fold(0, |all, mask| all | mask)
}

/// Computes `(better_mask, lower_efficiency_mask)` from single-group
/// `(efficiency_class, mask)` core entries and `(size, mask)` L3 cache domains.
///
/// `lower_efficiency_mask` contains only processors with a strictly lower
/// `EfficiencyClass` than `fastest` (e.g. Intel hybrid E-cores). Uniform-class
/// multi-CCD CPUs produce `lower_efficiency_mask == 0`, keeping their
/// secondary CCD out of default background isolation until verified on hardware.
fn better_and_slower_from(cores: &[(u8, u64)], caches: &[(u64, u64)]) -> Option<(u64, u64)> {
    let fastest = cores.iter().map(|core| core.0).max()?;
    let fast = cores.iter().filter(|core| core.0 == fastest).fold(0, |all, core| all | core.1);
    let slower = cores.iter().filter(|core| core.0 < fastest).fold(0, |all, core| all | core.1);
    let under = largest_cache_mask(caches, fast);
    let better = if under & fast != 0 { under & fast } else { fast };
    Some((better, slower))
}

/// The host's better cores and lower-efficiency cores, as masks of their
/// processors: `0` is the cores of the fastest class under the largest
/// third-level cache (or one sufficiently large domain when equal-sized L3
/// caches span multiple CCDs); `1` is the cores with a strictly lower
/// `EfficiencyClass` (empty on uniform-class CPUs). `None` where the host
/// does not describe its cores or has several processor groups.
fn better_and_slower() -> Option<(u64, u64)> {
    /// A cache's entry: its level at 8, its size at 12, its processors'
    /// mask at 40 and their group at 48.
    const ENTRY: usize = 56;
    let cores = classed_cores().ok()?;
    // (size, the processors under it) of each group-0 third-level cache.
    let caches: Vec<(u64, u64)> = described(CACHE)
        .unwrap_or_default()
        .iter()
        .filter(|entry| entry.len() >= ENTRY && entry[8] == 3 && word(entry, 48, 2) == 0)
        .map(|entry| (word(entry, 12, 4), word(entry, 40, 8)))
        .collect();
    better_and_slower_from(&cores, &caches)
}

/// What `LARP_CORES` asks for (the module's text).
#[derive(Clone, Copy, Debug, PartialEq)]
enum Mode {
    Fast,
    Title,
    Free,
}

/// The mode, read when first asked ([`start`]).
fn mode() -> Mode {
    static MODE: OnceLock<Mode> = OnceLock::new();
    *MODE.get_or_init(|| {
        let mode = parse_mode(std::env::var_os("LARP_CORES").as_deref());
        if mode == Mode::Free {
            tracing::info!("thread placement: LARP_CORES=free; nothing is bound");
        }
        mode
    })
}

/// `LARP_CORES` (`fast`, `title` or `free`), as [`larp_core::switch::word`]
/// reads it: anything else is [`Mode::Fast`].
fn parse_mode(value: Option<&std::ffi::OsStr>) -> Mode {
    match larp_core::switch::word_in("LARP_CORES", value, &["fast", "title", "free"]) {
        Some("title") => Mode::Title,
        Some("free") => Mode::Free,
        _ => Mode::Fast,
    }
}

/// Reads the mode and, in [`Mode::Fast`], which processors threads are
/// bound to, and has the layer's frame threads bound as they start. Called
/// once, before any title code runs.
pub fn start() {
    if bound_to().is_some() {
        larp_gpu::on_frame_thread(frame_thread);
        #[cfg(feature = "diagnostics")]
        larp_gpu::on_report(report);
    }
}

/// Minimum non-frame logical processors required before isolating background
/// workers (`dstorage` decompression and XMA audio decoding) away from
/// [`bound_to`].
const BG_MIN_CPUS: u32 = 4;

fn background_mask_for(allowed: u64, wanted: u64, slower: u64, bg_free: bool) -> Option<usize> {
    if bg_free || allowed == 0 || wanted == 0 || wanted == allowed {
        return None;
    }
    let other = (allowed & !wanted) & slower;
    (other.count_ones() >= BG_MIN_CPUS).then_some(other as usize)
}

/// Computes `(frame_mask, bg_mask)` from a single-group process affinity mask
/// `allowed` and the optional single-group `(better, slower)` masks. Returns
/// `(None, None)` when `allowed == 0`, when topology is multi-group/unknown
/// (`topology == None`), or when `better` covers none or all of `allowed`.
/// `bg_mask` is restricted to lower-`EfficiencyClass` cores (`slower`).
fn select_masks(
    allowed: u64,
    topology: Option<(u64, u64)>,
    bg_free: bool,
) -> (Option<usize>, Option<usize>) {
    let Some((better, slower)) = topology else {
        return (None, None);
    };
    let wanted = better & allowed;
    if allowed == 0 || wanted == 0 || wanted == allowed {
        return (None, None);
    }
    let bg = background_mask_for(allowed, wanted, slower, bg_free);
    (Some(wanted as usize), bg)
}

/// The processors for frame-critical threads (`0`) and background worker
/// threads (`1`), computed once in [`Mode::Fast`].
fn masks() -> (Option<usize>, Option<usize>) {
    static MASKS: OnceLock<(Option<usize>, Option<usize>)> = OnceLock::new();
    *MASKS.get_or_init(|| if mode() == Mode::Fast { chosen() } else { (None, None) })
}

/// The processors the title's threads and the layer's frame threads are
/// bound to (the module's text): in [`Mode::Fast`] the host's better cores
/// within the process's processors, where they are fewer than those;
/// otherwise none, and nothing is bound.
fn bound_to() -> Option<usize> {
    masks().0
}

/// The lower-efficiency non-frame processors (E-cores on hybrid CPUs) reserved
/// for heavy background workers (`dstorage` decompression and XMA audio
/// decoder workers) when at least [`BG_MIN_CPUS`] logical processors are available.
/// Uniform-class multi-CCD CPUs leave this `None`. Opt out with
/// `LARP_BG_CORES=free`.
fn bg_bound_to() -> Option<usize> {
    masks().1
}

fn chosen() -> (Option<usize>, Option<usize>) {
    let process = host!("kernel32.dll", "GetCurrentProcess": extern "system" fn() -> *mut c_void)();
    let get = host!("kernel32.dll", "GetProcessAffinityMask": extern "system" fn(*mut c_void, *mut usize, *mut usize) -> i32);
    let (mut allowed, mut system) = (0usize, 0usize);
    if get(process, &mut allowed, &mut system) == 0 {
        tracing::warn!("thread placement: the host would not say the process's processors; nothing is bound");
        return (None, None);
    }
    let Some(topology) = better_and_slower() else {
        tracing::info!("thread placement: the host does not describe its cores in one group; nothing is bound");
        return (None, None);
    };
    let bg_free = std::env::var("LARP_BG_CORES")
        .ok()
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("free"));
    let (Some(wanted), bg) = select_masks(allowed as u64, Some(topology), bg_free) else {
        tracing::info!(
            processors = listed(allowed as u64),
            "thread placement: the host's cores are all alike to the process; nothing is bound"
        );
        return (None, None);
    };
    let bg_desc = bg.map_or_else(|| "free".to_string(), |m| listed(m as u64));
    tracing::info!(
        bound = listed(wanted as u64),
        bg = bg_desc,
        free = listed(allowed as u64),
        "thread placement: the title's threads and the layer's frame threads are bound to the host's better cores \
         as each starts; background storage/XMA workers use bg when isolated, and all other threads run on free"
    );
    (Some(wanted), bg)
}

/// Whose a bound thread is.
#[derive(Clone, Copy)]
enum Side {
    Title,
    Layer,
}

/// Threads bound so far: `[0]` title threads, `[1]` layer frame threads,
/// `[2]` frame binds refused, `[3]` background worker threads, `[4]`
/// background binds refused.
static BOUND_THREADS: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

/// Binds `thread` to [`bound_to`]'s processors, if any.
fn bind(thread: *mut c_void, side: Side) {
    let Some(mask) = bound_to() else { return };
    let set = host!("kernel32.dll", "SetThreadAffinityMask": extern "system" fn(*mut c_void, usize) -> usize);
    if set(thread, mask) == 0 {
        if BOUND_THREADS[2].fetch_add(1, Relaxed) == 0 {
            tracing::warn!(
                error = %std::io::Error::last_os_error(),
                "thread placement: the host refused to bind a thread; it runs on all of the process's processors"
            );
        }
        return;
    }
    BOUND_THREADS[side as usize].fetch_add(1, Relaxed);
}

/// Whether title and audio-worker threads use the console's flush-to-zero
/// and denormals-are-zero mode. It avoids slow x86 denormal assists in long
/// audio tails; `LARP_DENORMALS=keep` leaves the host's mode unchanged.
fn flush_denormals() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("LARP_DENORMALS")
            .ok()
            .is_none_or(|v| !matches!(v.trim().to_ascii_lowercase().as_str(), "keep" | "0" | "off"))
    })
}

/// Apply the console's floating-point mode on a newly started worker thread.
pub fn console_float_mode() {
    if flush_denormals() {
        set_ftz_daz();
    }
}

const FTZ_DAZ: u32 = 0x8000 | 0x0040;

fn set_ftz_daz() {
    #[cfg(target_arch = "x86_64")]
    {
        let mut csr = 0u32;
        // SAFETY: reads and writes this thread's SSE control word; only the
        // two denormal bits change.
        unsafe {
            std::arch::asm!("stmxcsr [{}]", in(reg) &raw mut csr, options(nostack));
            csr |= FTZ_DAZ;
            std::arch::asm!("ldmxcsr [{}]", in(reg) &raw const csr, options(nostack));
        }
    }
}

fn current_thread() -> *mut c_void {
    host!("kernel32.dll", "GetCurrentThread": extern "system" fn() -> *mut c_void)()
}

/// Binds the calling thread, one that runs title code, where the title's
/// threads run (the module's text). Called first by such a thread.
pub fn title_thread() {
    console_float_mode();
    bind(current_thread(), Side::Title);
}

/// [`title_thread`] for a thread of the layer's that does a frame's work
/// (`larp_gpu::on_frame_thread`).
fn frame_thread() {
    bind(current_thread(), Side::Layer);
}

/// Logical processor count reserved for isolated background workers
/// (`bg_bound_to`), if background core isolation is active.
pub(crate) fn background_cpus() -> Option<usize> {
    bg_bound_to().map(|mask| mask.count_ones() as usize)
}

/// Binds the calling background worker thread (storage decompression, XMA
/// audio decoding) to the lower-`EfficiencyClass` non-frame cores (E-cores on
/// hybrid CPUs) when isolated, keeping the primary frame cores exclusive to
/// the title and GPU recording/submission threads.
pub(crate) fn background_thread() {
    console_float_mode();
    let Some(mask) = bg_bound_to() else { return };
    let set = host!("kernel32.dll", "SetThreadAffinityMask": extern "system" fn(*mut c_void, usize) -> usize);
    if set(current_thread(), mask) == 0 {
        if BOUND_THREADS[4].fetch_add(1, Relaxed) == 0 {
            tracing::warn!(
                error = %std::io::Error::last_os_error(),
                "thread placement: the host refused to bind a background thread; it runs on the process mask"
            );
        }
        return;
    }
    BOUND_THREADS[3].fetch_add(1, Relaxed);
}

/// The report's line, when threads were bound since the last one.
#[cfg(feature = "diagnostics")]
fn report() {
    static SAID: Mutex<[u64; 5]> = Mutex::new([0; 5]);
    let now: [u64; 5] = std::array::from_fn(|i| BOUND_THREADS[i].load(Relaxed));
    let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
    if *said == now {
        return;
    }
    *said = now;
    tracing::debug!(
        "thread placement: bound to the better cores so far: {} title threads, {} of the layer's frame threads \
         ({} refused); background pool: {} threads ({} refused)",
        now[0],
        now[1],
        now[2],
        now[3],
        now[4]
    );
}

/// `CREATE_SUSPENDED`.
const CREATE_SUSPENDED: u32 = 4;

/// A title image's new thread, bound where the title's threads run (the
/// module's text) before it runs: created suspended, bound, then let go
/// unless the title asked for it suspended.
pub extern "system" fn CreateThread(
    attributes: *const c_void,
    stack: usize,
    start: *const c_void,
    parameter: *mut c_void,
    flags: u32,
    id: *mut u32,
) -> *mut c_void {
    let create = host!("kernel32.dll", "CreateThread": extern "system" fn(*const c_void, usize, *const c_void, *mut c_void, u32, *mut u32) -> *mut c_void);
    if bound_to().is_none() {
        return create(attributes, stack, start, parameter, flags, id);
    }
    let thread = create(attributes, stack, start, parameter, flags | CREATE_SUSPENDED, id);
    if thread.is_null() {
        return thread;
    }
    bind(thread, Side::Title);
    if flags & CREATE_SUSPENDED == 0 {
        host!("kernel32.dll", "ResumeThread": extern "system" fn(*mut c_void) -> u32)(thread);
    }
    thread
}

/// A title image's mask for a thread: in [`Mode::Fast`] not passed on (the
/// module's text; the answer is the mask the thread is taken to have, the
/// better cores); in the other modes the host's call as it is.
pub extern "system" fn SetThreadAffinityMask(thread: *mut c_void, mask: usize) -> usize {
    static SAID: std::sync::Once = std::sync::Once::new();
    match bound_to() {
        Some(bound) => {
            SAID.call_once(|| {
                tracing::debug!(
                    asked = listed(mask as u64),
                    "thread placement: a title image places a thread with SetThreadAffinityMask; not passed on"
                )
            });
            bound
        }
        None => host!("kernel32.dll", "SetThreadAffinityMask": extern "system" fn(*mut c_void, usize) -> usize)(thread, mask),
    }
}

fn host_cores() -> Result<[u64; CONSOLE_PROCESSORS], NoCores> {
    // (efficiency class, the core's processors)
    let found = classed_cores()?;
    // On a host with two kinds of core, the faster kind (the higher class).
    let fastest = found.iter().map(|core| core.0).max().ok_or(NoCores::NotTold)?;
    let mut masks: Vec<u64> = found.iter().filter(|core| core.0 == fastest && core.1 != 0).map(|core| core.1).collect();
    masks.sort_unstable_by_key(|mask| mask.trailing_zeros());
    if masks.len() < CONSOLE_PROCESSORS {
        return Err(NoCores::Few(masks.len()));
    }
    Ok(std::array::from_fn(|k| masks[k]))
}

/// The processors of `mask` as text: "8-12", "0-7, 13".
fn listed(mask: u64) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut n = 0;
    while n < 64 {
        if mask >> n & 1 == 0 {
            n += 1;
            continue;
        }
        let first = n;
        while n < 64 && mask >> n & 1 == 1 {
            n += 1;
        }
        out.push(if n - 1 == first { format!("{first}") } else { format!("{first}-{}", n - 1) });
    }
    out.join(", ")
}

/// What the layer does with a mask the title places a thread with, in
/// [`Mode::Title`].
enum Placed {
    /// A mask of console processors: these host processors.
    Host(u64),
    /// A mask of console processors on a host with no core for each: the
    /// thread is not placed.
    Dropped,
    /// Not console processors (no processor, or one past the console's:
    /// the title's mask of "all", which it makes from the host's own
    /// count): to the host as it is.
    AsItIs,
}

fn placed(mask: u64) -> Placed {
    if mask == 0 || mask >> CONSOLE_PROCESSORS != 0 {
        return Placed::AsItIs;
    }
    match cores() {
        Ok(cores) => Placed::Host(
            (0..CONSOLE_PROCESSORS).filter(|k| mask >> k & 1 == 1).fold(0, |host, k| host | cores[k]),
        ),
        Err(_) => Placed::Dropped,
    }
}

/// Says each mask of console processors the title places threads with once,
/// with what became of it.
fn said(mask: u64, host: Option<u64>, done: bool) {
    static SAID: Mutex<Vec<u64>> = Mutex::new(Vec::new());
    let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
    if said.contains(&mask) {
        return;
    }
    said.push(mask);
    match host {
        Some(host) => tracing::debug!(
            console = listed(mask),
            host = listed(host),
            accepted = done,
            "thread placement: the title places a thread on console processors; it runs on the host's"
        ),
        None => tracing::debug!(console = listed(mask), "thread placement: the title places a thread on console processors; not passed on"),
    }
}

/// The title's placement of a thread: not passed on, or translated from the
/// console's processors to the host's, by the mode (the module's text).
pub extern "system" fn SetThreadGroupAffinity(
    thread: *mut c_void,
    affinity: *const GroupAffinity,
    previous: *mut GroupAffinity,
) -> i32 {
    let set = host!("kernel32.dll", "SetThreadGroupAffinity": extern "system" fn(*mut c_void, *const GroupAffinity, *mut GroupAffinity) -> i32);
    if affinity.is_null() {
        return set(thread, affinity, previous);
    }
    // SAFETY: the title passes a `GROUP_AFFINITY`.
    let asked = unsafe { affinity.read_unaligned() };
    let placed = if mode() == Mode::Title { placed(asked.mask as u64) } else { Placed::Dropped };
    match placed {
        Placed::AsItIs => set(thread, affinity, previous),
        Placed::Host(mask) => {
            // (The group as the title has it: it reads the thread's own
            // first, and the cores are all of group 0.)
            let host = GroupAffinity { mask: mask as usize, ..asked };
            let done = set(thread, &host, previous);
            said(asked.mask as u64, Some(mask), done != 0);
            done
        }
        Placed::Dropped => {
            said(asked.mask as u64, None, true);
            if previous.is_null() {
                return 1;
            }
            // What the thread has, as the call would have told it.
            let get = host!("kernel32.dll", "GetThreadGroupAffinity": extern "system" fn(*mut c_void, *mut GroupAffinity) -> i32);
            get(thread, previous)
        }
    }
}

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "placement",
        dlls: &[
            "kernel32.dll",
            "kernelbase.dll",
            "api-ms-win-core-processtopology-*",
            "api-ms-win-core-processthreads-*",
        ],
        exports: vec![hle_export!(SetThreadGroupAffinity), hle_export!(SetThreadAffinityMask), hle_export!(CreateThread)],
    }
}

#[cfg(test)]
mod tests {
    use super::{CONSOLE_PROCESSORS, Mode, largest_cache_mask, parse_mode};
    use std::ffi::OsStr;

    #[test]
    fn cores_mode_reads_each_word_whatever_its_case() {
        let mode = |v: &str| parse_mode(Some(OsStr::new(v)));
        assert_eq!(parse_mode(None), Mode::Fast, "unset");
        assert_eq!(mode("fast"), Mode::Fast);
        assert_eq!(mode("title"), Mode::Title);
        assert_eq!(mode("free"), Mode::Free);
        assert_eq!(mode("FREE"), Mode::Free);
        assert_eq!(mode(" Title\r"), Mode::Title);
    }

    #[test]
    fn cores_mode_reads_empty_and_other_values_as_fast() {
        let mode = |v: &str| parse_mode(Some(OsStr::new(v)));
        for value in ["", " ", "fre", "freely", "1"] {
            assert_eq!(mode(value), Mode::Fast, "{value:?}");
        }
    }

    #[test]
    fn symmetric_l3_domains_choose_one_console_sized_domain() {
        let first = 0xffff;
        let second = 0xffff_0000;
        assert_eq!(
            largest_cache_mask(&[(32, second), (32, first)], first | second),
            first
        );
    }

    #[test]
    fn symmetric_l3_domains_smaller_than_console_keep_the_union() {
        let first = 0x0fff;
        let second = 0x0fff_0000;
        assert_eq!(
            largest_cache_mask(&[(32, first), (32, second)], first | second),
            first | second
        );
    }

    #[test]
    fn symmetric_l3_tie_uses_the_exact_console_processor_threshold() {
        let fourteen = (1u64 << CONSOLE_PROCESSORS) - 1;
        let second_fourteen = fourteen << 16;
        assert_eq!(
            largest_cache_mask(
                &[(32, second_fourteen), (32, fourteen)],
                fourteen | second_fourteen
            ),
            fourteen
        );

        let thirteen = (1u64 << (CONSOLE_PROCESSORS - 1)) - 1;
        let second_thirteen = thirteen << 16;
        assert_eq!(
            largest_cache_mask(
                &[(32, second_thirteen), (32, thirteen)],
                thirteen | second_thirteen
            ),
            thirteen | second_thirteen
        );
    }

    #[test]
    fn unequal_l3_sizes_keep_the_largest_domain() {
        let first = 0xffff;
        let second = 0xffff_0000;
        assert_eq!(
            largest_cache_mask(&[(32, first), (96, second)], first | second),
            second
        );
    }

    #[test]
    fn a_single_largest_l3_domain_keeps_existing_selection() {
        let larger_cache = 0x0fff;
        let smaller_cache = 0xffff_0000;
        assert_eq!(
            largest_cache_mask(
                &[(96, larger_cache), (32, smaller_cache)],
                larger_cache | smaller_cache
            ),
            larger_cache
        );
    }

    #[test]
    fn selected_l3_mask_is_limited_to_the_fastest_class() {
        let first = 0xffff;
        let fastest = 0x00ff;
        assert_eq!(largest_cache_mask(&[(96, first)], fastest), fastest);
    }

    #[test]
    fn no_l3_cache_data_returns_an_empty_mask() {
        assert_eq!(largest_cache_mask(&[], u64::MAX), 0);
    }

    #[test]
    fn background_mask_isolates_hybrid_e_cores_but_skips_tiny_uniform_or_free() {
        use super::background_mask_for;
        let p_cores = 0x0000_ffffu64; // 0..15 (8P/16T)
        let e_cores = 0x00ff_0000u64; // 16..23 (8E, lower EfficiencyClass)
        assert_eq!(background_mask_for(p_cores | e_cores, p_cores, e_cores, false), Some(e_cores as usize));
        assert_eq!(background_mask_for(p_cores | e_cores, p_cores, e_cores, true), None);

        // Uniform-class dual-CCD (no lower EfficiencyClass cores -> slower == 0) stays unisolated.
        let ccd0 = 0x0000_ffffu64;
        let ccd1 = 0xffff_0000u64;
        assert_eq!(background_mask_for(ccd0 | ccd1, ccd0, 0, false), None);

        // Too few lower-efficiency cores (< 4) -> leave free.
        let two_e = 0x0003_0000u64;
        assert_eq!(background_mask_for(p_cores | two_e, p_cores, two_e, false), None);

        // Homogeneous CPU (allowed == wanted) -> None.
        assert_eq!(background_mask_for(p_cores, p_cores, 0, false), None);
    }

    #[test]
    fn uniform_class_two_l3_topology_leaves_background_unisolated_by_default() {
        use super::{better_and_slower_from, select_masks};
        // Symmetric dual-CCD CPU (e.g., 16C/32T with identical EfficiencyClass = 0
        // and two equal 32 MiB L3 domains: CCD0 = 0..15, CCD1 = 16..31).
        let cores: Vec<(u8, u64)> = (0..16).map(|c| (0u8, 0b11u64 << (c * 2))).collect();
        let ccd0 = 0x0000_ffffu64;
        let ccd1 = 0xffff_0000u64;
        let allowed = ccd0 | ccd1;
        let topo = better_and_slower_from(&cores, &[(32, ccd0), (32, ccd1)]);
        assert_eq!(topo, Some((ccd0, 0)));
        assert_eq!(select_masks(allowed, topo, false), (Some(ccd0 as usize), None));

        // Asymmetric L3 dual-CCD X3D (uniform EfficiencyClass = 0, 96 MiB on CCD1, 32 MiB on CCD0).
        let topo_x3d = better_and_slower_from(&cores, &[(32, ccd0), (96, ccd1)]);
        assert_eq!(topo_x3d, Some((ccd1, 0)));
        assert_eq!(select_masks(allowed, topo_x3d, false), (Some(ccd1 as usize), None));

        // Hybrid Intel topology (8P/16T EfficiencyClass = 1 + 8E EfficiencyClass = 0):
        // P-cores become frame mask and E-cores become background mask.
        let mut hybrid: Vec<(u8, u64)> = (0..8).map(|c| (1u8, 0b11u64 << (c * 2))).collect();
        hybrid.extend((16..24).map(|lp| (0u8, 1u64 << lp)));
        let p_cores = 0x0000_ffffu64;
        let e_cores = 0x00ff_0000u64;
        let topo_hybrid = better_and_slower_from(&hybrid, &[(30, p_cores | e_cores)]);
        assert_eq!(topo_hybrid, Some((p_cores, e_cores)));
        assert_eq!(
            select_masks(p_cores | e_cores, topo_hybrid, false),
            (Some(p_cores as usize), Some(e_cores as usize))
        );
        assert_eq!(
            select_masks(p_cores | e_cores, topo_hybrid, true),
            (Some(p_cores as usize), None)
        );

        // 4P/8T + 8E mobile hybrid (EfficiencyClass = 1 on 0..7, EfficiencyClass = 0 on 8..15):
        // isolates all 8 E-cores onto the background mask and respects `LARP_BG_CORES=free`.
        let mut hybrid_4p8e: Vec<(u8, u64)> = (0..4).map(|c| (1u8, 0b11u64 << (c * 2))).collect();
        hybrid_4p8e.extend((8..16).map(|lp| (0u8, 1u64 << lp)));
        let p4 = 0x00ffu64;
        let e8 = 0xff00u64;
        let topo_4p8e = better_and_slower_from(&hybrid_4p8e, &[(18, p4 | e8)]);
        assert_eq!(topo_4p8e, Some((p4, e8)));
        assert_eq!(
            select_masks(p4 | e8, topo_4p8e, false),
            (Some(p4 as usize), Some(e8 as usize))
        );
        assert_eq!(
            select_masks(p4 | e8, topo_4p8e, true),
            (Some(p4 as usize), None)
        );
    }

    #[test]
    fn multi_group_and_empty_mask_topologies_fall_back_without_binding() {
        use super::{NoCores, background_mask_for, parse_classed_cores, select_masks};
        let make_core_entry = |efficiency: u8, group_count: u16, group: u16, mask: u64| -> Vec<u8> {
            let mut entry = vec![0u8; 48];
            entry[9] = efficiency;
            entry[30..32].copy_from_slice(&group_count.to_le_bytes());
            entry[32..40].copy_from_slice(&mask.to_le_bytes());
            entry[40..42].copy_from_slice(&group.to_le_bytes());
            entry
        };

        // Single-group (group 0) parses cleanly.
        let single_group = vec![
            make_core_entry(1, 1, 0, 0x0003),
            make_core_entry(0, 1, 0, 0x0004),
        ];
        assert_eq!(parse_classed_cores(&single_group).ok(), Some(vec![(1, 0x0003), (0, 0x0004)]));

        // Any core in processor group > 0 or spanning multiple groups returns NoCores::Groups,
        // causing better_and_slower() -> None and select_masks() -> (None, None).
        let multi_group = vec![
            make_core_entry(1, 1, 0, 0x0003),
            make_core_entry(1, 1, 1, 0x0003),
        ];
        assert!(matches!(parse_classed_cores(&multi_group), Err(NoCores::Groups)));
        let multi_group_count = vec![make_core_entry(1, 2, 0, 0x0003)];
        assert!(matches!(parse_classed_cores(&multi_group_count), Err(NoCores::Groups)));
        assert_eq!(select_masks(0xffff_ffff, None, false), (None, None));

        // Empty allowed mask or disjoint allowed/better mask falls back cleanly to (None, None).
        assert_eq!(select_masks(0, Some((0x0000_ffff, 0x00ff_0000)), false), (None, None));
        assert_eq!(select_masks(0x0000_ffff, Some((0xffff_0000, 0x00ff_0000)), false), (None, None));
        assert_eq!(background_mask_for(0, 0, 0, false), None);
    }
}
