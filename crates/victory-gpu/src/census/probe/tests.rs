//! The probe on this PC: a title-like thread's read of a probed page is a
//! CPU read and goes on with the right bytes; our own reads, copies and
//! writes and the kernel's never fail; the guards get back what they left.

use super::*;

use std::io::{Read, Seek, Write};

use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, VirtualAlloc, VirtualFree,
};

std::arch::global_asm!(
    ".globl victory_census_title_read",
    ".globl victory_census_title_write",
    ".globl victory_census_title_end",
    // Stands for the title's code (`super::super::title_code`). rcx: an
    // address; rax: the qword there.
    "victory_census_title_read:",
    "mov rax, qword ptr [rcx]",
    "ret",
    // rcx: an address, rdx: the qword to store there.
    "victory_census_title_write:",
    "mov qword ptr [rcx], rdx",
    "ret",
    "victory_census_title_end:",
    "nop",
);

unsafe extern "C" {
    fn victory_census_title_read(at: *const u64) -> u64;
    fn victory_census_title_write(at: *mut u64, value: u64);
    fn victory_census_title_end();
}

/// The two routines above as the title's code; their range.
fn title_code_here() -> std::ops::Range<usize> {
    let from = victory_census_title_read as *const () as usize;
    let to = victory_census_title_end as *const () as usize;
    super::super::title_code(from, to - from);
    from..to
}

/// One probe test at a time: the slots and what ended are the process's.
static ONE: Mutex<()> = Mutex::new(());

fn one() -> std::sync::MutexGuard<'static, ()> {
    ONE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Committed read-write pages, each qword its own number times 3 plus 1.
struct Pages(usize, usize);

impl Pages {
    fn new(pages: usize) -> Pages {
        let len = pages * PAGE;
        // SAFETY: a fresh allocation of ours.
        let at = unsafe {
            VirtualAlloc(
                std::ptr::null(),
                len,
                MEM_RESERVE | MEM_COMMIT,
                PAGE_READWRITE,
            )
        } as usize;
        assert_ne!(at, 0);
        for i in 0..len / 8 {
            // SAFETY: inside the allocation.
            unsafe { ((at + i * 8) as *mut u64).write(i as u64 * 3 + 1) };
        }
        Pages(at, len)
    }

    fn key(&self) -> Key {
        (self.0 as u64, self.1 as u64)
    }

    fn page(&self, k: usize) -> usize {
        self.0 + k * PAGE
    }

    /// What the qword at `at` was filled with.
    fn was(&self, at: usize) -> u64 {
        ((at - self.0) / 8) as u64 * 3 + 1
    }
}

impl Drop for Pages {
    fn drop(&mut self) {
        end_in(self.0, self.0 + self.1, how::MAPPING);
        let _ = drain();
        // SAFETY: our allocation, whole.
        unsafe { VirtualFree(self.0 as *mut _, 0, MEM_RELEASE) };
    }
}

/// The hold, when the guards and the mappings can be had.
fn hold() -> crate::watch::ProbeHold {
    let began = std::time::Instant::now();
    loop {
        if let Some(hold) = crate::watch::probe_hold() {
            return hold;
        }
        assert!(began.elapsed().as_secs() < 20, "the guards were never free");
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

fn arm_now(key: Key, page: usize) -> Result<(), Refused> {
    let hold = hold();
    arm(&hold, key, page, 0)
}

/// How the probes of `page` ended since the last look.
fn ended(page: usize) -> Vec<Ended> {
    drain().into_iter().filter(|e| e.page == page).collect()
}

fn protection(at: usize) -> u32 {
    query(at).expect("a page").Protect
}

#[test]
fn a_title_read_of_a_probed_page_is_a_cpu_read_and_reads_its_bytes() {
    let _one = one();
    let code = title_code_here();
    let mem = Pages::new(4);
    let page = mem.page(1);
    arm_now(mem.key(), page).expect("armed");
    assert!(live());
    assert_eq!(protection(page), PAGE_NOACCESS);
    // Twice is refused.
    assert_eq!(arm_now(mem.key(), page), Err(Refused::Twice));
    let at = page + 0x18;
    // SAFETY: inside our pages; the title's code reads them on its own thread.
    let got = std::thread::spawn(move || unsafe { victory_census_title_read(at as *const u64) })
        .join()
        .expect("no fault");
    assert_eq!(got, mem.was(at));
    let e = ended(page);
    assert_eq!(e.len(), 1, "{e:?}");
    assert_eq!((e[0].how, e[0].key), (how::READ, mem.key()));
    assert!(code.contains(&e[0].code), "{:#x} in {code:x?}", e[0].code);
    // As it was before.
    assert_eq!(protection(page), PAGE_READWRITE);
    // A write of the title's is told as one, and lands.
    arm_now(mem.key(), page).expect("armed again");
    // SAFETY: as above.
    std::thread::spawn(move || unsafe { victory_census_title_write(at as *mut u64, 0x5eed) })
        .join()
        .expect("no fault");
    // SAFETY: inside our pages, readable again.
    assert_eq!(unsafe { (at as *const u64).read() }, 0x5eed);
    let e = ended(page);
    assert_eq!(e.iter().map(|e| e.how).collect::<Vec<_>>(), [how::WRITE]);
}

#[test]
fn our_own_reads_copies_and_writes_of_a_probed_page_never_fail() {
    let _one = one();
    title_code_here();
    assert!(crate::safecopy::on());
    let mem = Pages::new(4);
    let page = mem.page(2);
    // A plain read of ours, on another thread.
    arm_now(mem.key(), page).expect("armed");
    let at = page + 0x40;
    // SAFETY: inside our pages.
    let got = std::thread::spawn(move || unsafe { std::ptr::read_volatile(at as *const u64) })
        .join()
        .expect("no fault");
    assert_eq!(got, mem.was(at));
    let e = ended(page);
    assert_eq!(e.iter().map(|e| e.how).collect::<Vec<_>>(), [how::OURS]);
    assert!(!code_name(e[0].code).is_empty());
    // A copy of ours (`crate::safecopy`, how refreshes read title memory):
    // it does not fail, and has the bytes; across the page, from the one before.
    arm_now(mem.key(), page).expect("armed");
    let mut to = vec![0u8; 2 * PAGE];
    // SAFETY: our pages and our buffer.
    assert!(unsafe {
        crate::safecopy::copy(to.as_mut_ptr(), (page - PAGE) as *const u8, 2 * PAGE)
    });
    for i in 0..2 * PAGE / 8 {
        let got = u64::from_le_bytes(to[i * 8..i * 8 + 8].try_into().unwrap());
        assert_eq!(got, mem.was(page - PAGE + i * 8));
    }
    assert_eq!(
        ended(page).iter().map(|e| e.how).collect::<Vec<_>>(),
        [how::OURS]
    );
    // A write of ours lands (a landing's).
    arm_now(mem.key(), page).expect("armed");
    let from = [0xabu8; 64];
    // SAFETY: our buffer and our pages.
    assert!(unsafe { crate::safecopy::copy(page as *mut u8, from.as_ptr(), 64) });
    // SAFETY: inside our pages.
    assert_eq!(
        unsafe { (page as *const u64).read() },
        0xabab_abab_abab_abab
    );
    assert_eq!(
        ended(page).iter().map(|e| e.how).collect::<Vec<_>>(),
        [how::OURS]
    );
    // Many threads at once on one probed page: all go on, one ends it.
    arm_now(mem.key(), page).expect("armed");
    let at = page + 0x800;
    let want = mem.was(at);
    std::thread::scope(|s| {
        for k in 0..8 {
            s.spawn(move || {
                // SAFETY: inside our pages.
                let got = if k % 2 == 0 {
                    unsafe { victory_census_title_read(at as *const u64) }
                } else {
                    unsafe { std::ptr::read_volatile(at as *const u64) }
                };
                assert_eq!(got, want);
            });
        }
    });
    assert_eq!(ended(page).len(), 1);
    assert!(!live());
}

#[test]
fn the_kernel_s_writes_and_reads_never_fail_and_its_pages_are_never_probed() {
    let _one = one();
    super::super::MODE_IN_TEST.set(2);
    assert!(wanted());
    let mem = Pages::new(8);
    let dir = tempfile::tempdir().expect("a folder");
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .open(dir.path().join("census.bin"))
        .expect("a file");
    let bytes: Vec<u8> = (0..PAGE).map(|i| (i * 7) as u8).collect();
    file.write_all(&bytes).expect("written");
    // A file read into a probed page (the runtime's `ReadFile` tells first).
    let page = mem.page(3);
    arm_now(mem.key(), page).expect("armed");
    {
        let _kernel = crate::watch::kernel_writing(page, PAGE);
        file.rewind().expect("rewound");
        // SAFETY: our page, opened for the kernel.
        let to = unsafe { std::slice::from_raw_parts_mut(page as *mut u8, PAGE) };
        file.read_exact(to)
            .expect("the kernel's write does not fail");
        assert_eq!(to, &bytes[..]);
    }
    assert_eq!(
        ended(page).iter().map(|e| e.how).collect::<Vec<_>>(),
        [how::KERNEL]
    );
    // Never probed again.
    assert_eq!(arm_now(mem.key(), page), Err(Refused::Kernel));
    // A file write out of a probed page (the runtime's `WriteFile` tells).
    let page = mem.page(5);
    arm_now(mem.key(), page).expect("armed");
    crate::watch::kernel_reading(page, PAGE);
    // SAFETY: our page, opened for the kernel.
    let from = unsafe { std::slice::from_raw_parts(page as *const u8, PAGE) };
    file.write_all(from)
        .expect("the kernel's read does not fail");
    assert_eq!(
        ended(page).iter().map(|e| e.how).collect::<Vec<_>>(),
        [how::KERNEL]
    );
    // Nor what DirectStorage writes into (the runtime's `kernel_will_write`).
    let page = mem.page(6);
    crate::watch::kernel_will_write(page, PAGE);
    assert_eq!(arm_now(mem.key(), page), Err(Refused::Kernel));
    // Why the runtime must tell: untold, the kernel's read of a probed page
    // fails (it faults into no handler).
    let page = mem.page(7);
    arm_now(mem.key(), page).expect("armed");
    // SAFETY: our page; the kernel checks it.
    let from = unsafe { std::slice::from_raw_parts(page as *const u8, PAGE) };
    assert!(file.write_all(from).is_err());
    forget(page, PAGE);
    assert_eq!(
        ended(page).iter().map(|e| e.how).collect::<Vec<_>>(),
        [how::MAPPING]
    );
    super::super::MODE_IN_TEST.set(0);
}

#[test]
fn the_guards_get_back_what_they_left_and_rounds_end_untouched() {
    let _one = one();
    title_code_here();
    let mem = Pages::new(4);
    let page = mem.page(1);
    // Read-only, as the guards leave a block a refresh took.
    let mut old = 0;
    // SAFETY: our page.
    assert_ne!(
        unsafe { VirtualProtect(page as *const _, PAGE, PAGE_READONLY, &mut old) },
        0
    );
    arm_now(mem.key(), page).expect("armed");
    // The title reads it: read-only again, and the bytes are there.
    let at = page + 8;
    // SAFETY: inside our pages.
    let got = std::thread::spawn(move || unsafe { victory_census_title_read(at as *const u64) })
        .join()
        .expect("no fault");
    assert_eq!(got, mem.was(at));
    assert_eq!(protection(page), PAGE_READONLY);
    assert_eq!(
        ended(page).iter().map(|e| e.how).collect::<Vec<_>>(),
        [how::READ]
    );
    // The guards change its protection: the probe ends first, and they find
    // what they left.
    arm_now(mem.key(), page).expect("armed");
    let block = page / (64 << 10);
    protecting(block, block + 1, 64 << 10);
    assert_eq!(protection(page), PAGE_READONLY);
    assert_eq!(
        ended(page).iter().map(|e| e.how).collect::<Vec<_>>(),
        [how::GUARDS]
    );
    // SAFETY: our page.
    assert_ne!(
        unsafe { VirtualProtect(page as *const _, PAGE, PAGE_READWRITE, &mut old) },
        0
    );
    // A round's end: untouched, armed for as long as it was.
    arm_now(mem.key(), page).expect("armed");
    std::thread::sleep(std::time::Duration::from_millis(5));
    end_round();
    let e = ended(page);
    assert_eq!(
        e.iter().map(|e| e.how).collect::<Vec<_>>(),
        [how::UNTOUCHED]
    );
    assert!(e[0].armed_ns >= 4_000_000, "{}", e[0].armed_ns);
    assert_eq!(protection(page), PAGE_READWRITE);
    // A page whose protection someone else changed meanwhile is left as it is.
    arm_now(mem.key(), page).expect("armed");
    // SAFETY: our page.
    assert_ne!(
        unsafe { VirtualProtect(page as *const _, PAGE, PAGE_READONLY, &mut old) },
        0
    );
    end_round();
    assert_eq!(
        ended(page).iter().map(|e| e.how).collect::<Vec<_>>(),
        [how::LOST]
    );
    assert_eq!(protection(page), PAGE_READONLY);
    // A probed page whose mapping changes: back first.
    // SAFETY: our page.
    assert_ne!(
        unsafe { VirtualProtect(page as *const _, PAGE, PAGE_READWRITE, &mut old) },
        0
    );
    arm_now(mem.key(), page).expect("armed");
    crate::watch::title_memory_unmapping(page, PAGE);
    assert_eq!(protection(page), PAGE_READWRITE);
    assert_eq!(
        ended(page).iter().map(|e| e.how).collect::<Vec<_>>(),
        [how::MAPPING]
    );
    // Memory that is not read-write or the guards' read-only is not ours to probe.
    // SAFETY: our page.
    assert_ne!(
        unsafe { VirtualProtect(page as *const _, PAGE, PAGE_EXECUTE_READ, &mut old) },
        0
    );
    assert_eq!(arm_now(mem.key(), page), Err(Refused::Protection));
    assert_eq!(protection(page), PAGE_EXECUTE_READ);
    assert!(!live());
}

#[test]
fn the_mode_off_changes_nothing() {
    let _one = one();
    assert_eq!(super::super::mode(), 0);
    assert!(!wanted());
    let mem = Pages::new(2);
    let page = mem.page(0);
    // Off, the runtime's word changes nothing, nothing may be probed, no
    // thread starts.
    kernel(page, PAGE);
    assert!(!kernel_page(page));
    assert!(!may_probe(mem.key(), super::super::path::HOST_COPY));
    start();
    // A page no-access by someone else's hand faults as before: our copies
    // fail on it, the handler takes nothing for a probe.
    let mut old = 0;
    // SAFETY: our page.
    assert_ne!(
        unsafe { VirtualProtect(page as *const _, PAGE, PAGE_NOACCESS, &mut old) },
        0
    );
    assert!(!fault(0, page, 0));
    let mut to = [0u8; 8];
    // SAFETY: our pages and buffer.
    assert!(!unsafe { crate::safecopy::copy(to.as_mut_ptr(), page as *const u8, 8) });
    // SAFETY: our page.
    assert_ne!(
        unsafe { VirtualProtect(page as *const _, PAGE, PAGE_READWRITE, &mut old) },
        0
    );
}

#[test]
fn pages_probed_lie_wholly_in_their_block_and_move_about_it() {
    assert_eq!(page_of((0x1000_0100, 0x100), 0), None);
    assert_eq!(page_of((0x1000_0100, 0x1000), 0), None);
    assert_eq!(page_of((0x1000_0100, 0x1f00), 0), Some(0x1000_1000));
    let key = (0x9_0000_0000, 64 << 20);
    let pages: std::collections::BTreeSet<usize> =
        (0..64).filter_map(|k| page_of(key, k)).collect();
    assert_eq!(pages.len(), 64);
    assert!(
        pages.iter().all(|&p| p % PAGE == 0
            && p >= 0x9_0000_0000
            && p + PAGE <= 0x9_0000_0000 + (64 << 20))
    );
    let _one = one();
    super::super::MODE_IN_TEST.set(2);
    use super::super::path as p;
    assert!(may_probe(key, p::HOST_COPY | p::WATCHED));
    assert!(may_probe(key, p::CARD_COPY | p::WINDOW | p::WRITE_COMBINED));
    assert!(!may_probe(key, p::HOST_COPY | p::WINDOW));
    assert!(!may_probe(key, p::IN_PLACE));
    super::super::MODE_IN_TEST.set(0);
}
