#!/usr/bin/env python3
"""Reads a sampling profile written by `VICTORY_PROFILE` (crates/victory-loader/src/profile.rs) and says where the
process's time went and what its threads waited for, with the host's functions named from the build's .pdb (through
DbgHelp) and the system's from their exports.

  python -I scripts\\profile-report.py <profile.txt> [--exe target\\diag\\victory.exe] [--top 25] [--window 60]
  python -I scripts\\profile-report.py --lookup <function name> [--exe ...]     (a round trip through the .pdb)

The profile file has `thread <id> <start> <cpu ms> <samples> <name>` lines and `stack <thread> <phase> <count>
<frame>;<frame>;...` lines (innermost frame first, `module+0xrva`). A thread that waits is sampled like one that
runs: its innermost frame is then a system call. The report splits the samples into waiting and running, says how
many cores the process kept busy, and for each of the busiest threads names what it waited in and who called the
wait (the first frame of the host, or the title's code page).

Phase is where the title's frame was: 0 after a present until the first list call, 1 until the first submission,
2 behind it, 3 inside a submission.

The .pdb must be the one of the executable that was profiled: copy the exe and its .pdb beside the run, do not
rebuild before reading the report.
"""
import argparse
import bisect
import ctypes
import os
import re
import sys
from collections import Counter, defaultdict
from ctypes import wintypes as wt

MAX_NAME = 1024
SYMOPT_UNDNAME = 0x2
SYMOPT_DEFERRED_LOADS = 0x4
SYMOPT_FAIL_CRITICAL_ERRORS = 0x200


class SYMBOL_INFOW(ctypes.Structure):
    _fields_ = [
        ("SizeOfStruct", wt.ULONG),
        ("TypeIndex", wt.ULONG),
        ("Reserved", ctypes.c_uint64 * 2),
        ("Index", wt.ULONG),
        ("Size", wt.ULONG),
        ("ModBase", ctypes.c_uint64),
        ("Flags", wt.ULONG),
        ("Value", ctypes.c_uint64),
        ("Address", ctypes.c_uint64),
        ("Register", wt.ULONG),
        ("Scope", wt.ULONG),
        ("Tag", wt.ULONG),
        ("NameLen", wt.ULONG),
        ("MaxNameLen", wt.ULONG),
        ("Name", wt.WCHAR * 1),
    ]


def exports_of(path):
    """(rva, name) of a PE file's named exports, sorted: the names of system DLL functions without symbols."""
    import struct

    try:
        data = open(path, "rb").read()
        pe = struct.unpack_from("<I", data, 0x3C)[0]
        if data[pe : pe + 4] != b"PE\0\0":
            return []
        nsec = struct.unpack_from("<H", data, pe + 6)[0]
        opt_size = struct.unpack_from("<H", data, pe + 20)[0]
        opt = pe + 24
        magic = struct.unpack_from("<H", data, opt)[0]
        dd = opt + (112 if magic == 0x20B else 96)
        exp_rva, exp_size = struct.unpack_from("<II", data, dd)
        if not exp_rva:
            return []
        sections = []
        sec = opt + opt_size
        for i in range(nsec):
            vsize, vaddr, rsize, raddr = struct.unpack_from("<IIII", data, sec + 40 * i + 8)
            sections.append((vaddr, max(vsize, rsize), raddr))

        def off(rva):
            for vaddr, size, raddr in sections:
                if vaddr <= rva < vaddr + size:
                    return rva - vaddr + raddr
            return None

        e = off(exp_rva)
        nfuncs, nnames, a_funcs, a_names, a_ords = struct.unpack_from("<IIIII", data, e + 20)
        funcs, names, ords = off(a_funcs), off(a_names), off(a_ords)
        out = []
        for i in range(nnames):
            name_rva = struct.unpack_from("<I", data, names + 4 * i)[0]
            o = off(name_rva)
            end = data.index(b"\0", o)
            ordinal = struct.unpack_from("<H", data, ords + 2 * i)[0]
            rva = struct.unpack_from("<I", data, funcs + 4 * ordinal)[0]
            if not (exp_rva <= rva < exp_rva + exp_size):  # not a forwarder
                out.append((rva, data[o:end].decode("ascii", "replace")))
        out.sort()
        return out
    except Exception:
        return []


class Symbols:
    """Names for module+rva: the executable's from its .pdb (DbgHelp), the others' from their exports."""

    def __init__(self, exe, extra_dirs):
        self.dbg = ctypes.WinDLL("dbghelp.dll")
        d = self.dbg
        d.SymSetOptions.argtypes = [wt.DWORD]
        d.SymInitializeW.argtypes = [wt.HANDLE, wt.LPCWSTR, wt.BOOL]
        d.SymLoadModuleExW.argtypes = [wt.HANDLE, wt.HANDLE, wt.LPCWSTR, wt.LPCWSTR, ctypes.c_uint64, wt.DWORD, ctypes.c_void_p, wt.DWORD]
        d.SymLoadModuleExW.restype = ctypes.c_uint64
        d.SymFromAddrW.argtypes = [wt.HANDLE, ctypes.c_uint64, ctypes.POINTER(ctypes.c_uint64), ctypes.POINTER(SYMBOL_INFOW)]
        d.SymFromNameW.argtypes = [wt.HANDLE, wt.LPCWSTR, ctypes.POINTER(SYMBOL_INFOW)]
        self.process = ctypes.c_void_p(0x1234)  # an identity for the session; no process is opened
        # (no deferred loads: with them the first address looked up before any name was not found, nor were later ones)
        d.SymSetOptions(SYMOPT_UNDNAME | SYMOPT_FAIL_CRITICAL_ERRORS)
        self.exe = os.path.abspath(exe)
        if not d.SymInitializeW(self.process, os.path.dirname(self.exe), False):
            raise OSError("SymInitializeW failed")
        system = os.path.join(os.environ.get("SystemRoot", r"C:\Windows"), "System32")
        self.dirs = [os.path.dirname(self.exe)] + extra_dirs + [system]
        # the Intel driver's user-mode libraries live in the driver store
        store = os.path.join(system, "DriverStore", "FileRepository")
        if os.path.isdir(store):
            for sub in os.listdir(store):
                if sub.lower().startswith(("iigd", "igdlh", "iigdlh", "kit")):
                    self.dirs.append(os.path.join(store, sub))
        self.modules = {}
        self.exports = {}
        self.next_base = 0x100000000000
        self.cache = {}
        self.buf = ctypes.create_string_buffer(ctypes.sizeof(SYMBOL_INFOW) + 2 * MAX_NAME)
        # the executable first: DbgHelp did not name addresses in it when it was loaded after other modules
        self.load(os.path.basename(self.exe))

    def path_of(self, module):
        low = module.lower()
        if low == os.path.basename(self.exe).lower() or low == "victory.exe":
            return self.exe
        for d in self.dirs:
            p = os.path.join(d, module)
            if os.path.isfile(p):
                return p
        return None

    def load(self, module):
        low = module.lower()
        if low in self.modules:
            return self.modules[low]
        path = self.path_of(module)
        base = self.next_base
        self.next_base += 0x10000000000
        loaded = 0
        if path and path == self.exe:
            loaded = self.dbg.SymLoadModuleExW(self.process, None, path, None, base, 0, None, 0)
        self.modules[low] = (base, bool(loaded), path)
        return self.modules[low]

    def _sym(self):
        sym = ctypes.cast(self.buf, ctypes.POINTER(SYMBOL_INFOW))
        sym.contents.SizeOfStruct = ctypes.sizeof(SYMBOL_INFOW)
        sym.contents.MaxNameLen = MAX_NAME
        return sym

    def _export(self, module, path, rva):
        low = module.lower()
        if low not in self.exports:
            ex = exports_of(path) if path else []
            self.exports[low] = ([r for r, _ in ex], [n for _, n in ex])
        rvas, names = self.exports[low]
        i = bisect.bisect_right(rvas, rva) - 1
        if i >= 0 and rva - rvas[i] < 0x200:  # a stub's inside; further off is some other, unexported function
            return "%s!%s+0x%x" % (module, names[i], rva - rvas[i])
        return None

    def name(self, frame):
        """`module+0xrva` -> `module!function+0xoffset` when a symbol is known, else unchanged."""
        if frame in self.cache:
            return self.cache[frame]
        m = re.fullmatch(r"(.+)\+0x([0-9a-fA-F]+)", frame)
        out = frame
        if m:
            module, rva = m.group(1), int(m.group(2), 16)
            base, ok, path = self.load(module)
            if ok:
                sym = self._sym()
                disp = ctypes.c_uint64(0)
                if self.dbg.SymFromAddrW(self.process, base + rva, ctypes.byref(disp), sym):
                    s = sym.contents
                    nm = ctypes.wstring_at(ctypes.addressof(s) + SYMBOL_INFOW.Name.offset, s.NameLen)
                    out = "%s!%s+0x%x" % (module, nm, disp.value)
            elif path:
                out = self._export(module, path, rva) or frame
        self.cache[frame] = out
        return out

    def lookup(self, name):
        base, ok, _ = self.load(os.path.basename(self.exe))
        if not ok:
            return None
        sym = self._sym()
        if not self.dbg.SymFromNameW(self.process, name, sym):
            return None
        return sym.contents.Address - base, sym.contents.Size


def strip_offset(name):
    return re.sub(r"\+0x[0-9a-fA-F]+$", "", name)


def module_of(name):
    return (name.split("!", 1)[0] if "!" in name else re.sub(r"\+0x[0-9a-fA-F]+$", "", name)).lower()


def short(name, width=140):
    name = re.sub(r"::\{\{closure\}\}", "::{closure}", name)
    return name if len(name) <= width else name[: width - 3] + "..."


SYSTEM = {"ntdll.dll", "kernelbase.dll", "kernel32.dll", "win32u.dll", "user32.dll", "ucrtbase.dll", "vcruntime140.dll", "msvcp140.dll"}
# innermost frames in a system module that are work, not waiting
WORK = re.compile(r"^(Rtl(Allocate|Free|Re|Zero|Fill|Move|Copy|Compare|pLowFrag|Lock|Unlock|Enter|Leave|Try)|memcpy|memmove|memset|memcmp|Ldr|Nt(Allocate|Free|Protect|Query|Map|Unmap|Set|Flush)|Heap)", re.I)


def is_title(module):
    return module.startswith("victory-image-")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("profile", nargs="?")
    ap.add_argument("--exe", default=os.path.join(os.path.dirname(__file__), "..", "target", "diag", "victory.exe"))
    ap.add_argument("--top", type=int, default=25)
    ap.add_argument("--window", type=float, default=60.0, help="seconds the profile covers (for the cores busy)")
    ap.add_argument("--threads", type=int, default=6, help="how many of the busiest threads get a section")
    ap.add_argument("--dirs", nargs="*", default=[], help="more folders to look for modules in (the game's, the driver's)")
    ap.add_argument("--lookup", help="resolve a function of the executable by name and name its first address back")
    ap.add_argument("--stacks", type=int, default=0, help="also print the most common stacks of this thread id (host frames, innermost first)")
    ap.add_argument("--depth", type=int, default=9, help="host frames per stack for --stacks")
    a = ap.parse_args()

    syms = Symbols(a.exe, a.dirs)
    if a.lookup:
        found = syms.lookup(a.lookup)
        print("lookup", a.lookup, "->", found)
        if found:
            rva, size = found
            print("  back:", syms.name("%s+0x%x" % (os.path.basename(a.exe), rva + 4)))
        return
    if not a.profile:
        ap.error("a profile file is needed")

    rounds = 0
    phases = {}
    threads = {}
    stacks = []
    for line in open(a.profile, encoding="utf-8", errors="replace"):
        line = line.rstrip("\n")
        if line.startswith("rounds "):
            rounds = int(line.split()[1])
        elif line.startswith("phase "):
            _, p, n = line.split()
            phases[int(p)] = int(n)
        elif line.startswith("thread "):
            parts = line.split(" ", 5)
            tid = int(parts[1])
            threads[tid] = {"start": parts[2], "cpu_ms": int(parts[3]), "samples": int(parts[4]), "name": parts[5] if len(parts) > 5 else ""}
        elif line.startswith("stack "):
            _, tid, phase, count, frames = line.split(" ", 4)
            stacks.append((int(tid), int(phase), int(count), [f for f in frames.split(";") if f]))
    total_cpu = sum(t["cpu_ms"] for t in threads.values())
    print("profile %s: %d rounds, %d threads, %d samples in %d distinct stacks" % (a.profile, rounds, len(threads), sum(c for _, _, c, _ in stacks), len(stacks)))
    print("the threads used %.1f s of processor time in a window of %.0f s: %.2f cores busy on average" % (total_cpu / 1000.0, a.window, total_cpu / 1000.0 / a.window))
    print("rounds by the title's frame phase:", dict(sorted(phases.items())), "(0 after a present, 1 recording, 2 behind a submission, 3 in a submission)")

    per = defaultdict(lambda: {"wait": 0, "run": 0, "waits": Counter(), "wait_by": Counter(), "run_by": Counter(), "incl": Counter()})
    wait_by_host = Counter()
    for tid, phase, count, frames in stacks:
        names = [syms.name(f) for f in frames]
        top = names[0]
        mod = module_of(top)
        fn = strip_offset(top.split("!", 1)[1]) if "!" in top else None
        waiting = mod in SYSTEM and not (fn and WORK.match(fn)) and (fn is not None or mod == "ntdll.dll")
        t = per[tid]
        # who is to blame: the first host frame, else the first title frame (its 4 KiB page), else "system only"
        who = None
        for f, n in zip(frames, names):
            if module_of(n) == "victory.exe" and "!" in n:
                who = strip_offset(n)
                break
        if who is None:
            for f in frames:
                m = re.fullmatch(r"(.+)\+0x([0-9a-fA-F]+)", f)
                if m and is_title(m.group(1).lower()):
                    who = "title code page %s+0x%x" % (m.group(1)[:20], int(m.group(2), 16) & ~0xFFF)
                    break
        who = who or "(system code only)"
        if waiting:
            t["wait"] += count
            t["waits"][strip_offset(top)] += count
            t["wait_by"][who] += count
            wait_by_host[who] += count
        else:
            t["run"] += count
            t["run_by"][who if mod in SYSTEM or is_title(mod) else strip_offset(top)] += count
        seen = set()
        for n in names:
            if module_of(n) == "victory.exe" and "!" in n:
                k = strip_offset(n)
                if k not in seen:
                    seen.add(k)
                    t["incl"][k] += count

    def kind(tid):
        s = threads[tid]["start"]
        n = threads[tid]["name"]
        if n:
            return n
        return "the title's thread" if "victory-image-" in s else s

    print("\n== threads by processor time in the window")
    print("%8s %8s %6s %7s %7s  %s" % ("id", "cpu s", "busy%", "running", "waiting", "name"))
    for tid, t in sorted(threads.items(), key=lambda kv: -kv[1]["cpu_ms"])[: a.top]:
        p = per[tid]
        print("%8d %8.1f %5.0f%% %7d %7d  %s" % (tid, t["cpu_ms"] / 1000.0, 100.0 * t["cpu_ms"] / 1000.0 / a.window, p["run"], p["wait"], kind(tid)))

    all_wait = sum(wait_by_host.values()) or 1
    print("\n== all threads: what the waits were called from (share of all waiting samples)")
    for who, n in wait_by_host.most_common(a.top):
        print("  %5.1f%%  %7d  %s" % (100.0 * n / all_wait, n, short(who)))

    if a.stacks:
        chains = Counter()
        for tid, phase, count, frames in stacks:
            if tid != a.stacks:
                continue
            names = [syms.name(f) for f in frames]
            host = []
            for n in names:
                if module_of(n) == "victory.exe" and "!" in n:
                    k = short(strip_offset(n.split("!", 1)[1]), 70)
                    if not host or host[-1] != k:
                        host.append(k)
            top = strip_offset(names[0])
            chains[(short(top, 40), tuple(host[: a.depth]))] += count
        print("\n== thread %d: the most common stacks (the system call, then the host's frames, innermost first)" % a.stacks)
        for (top, host), n in chains.most_common(a.top):
            print("%6d  %s <- %s" % (n, top, " <- ".join(host) if host else "(no host frame)"))

    busiest = sorted(threads, key=lambda t: -threads[t]["cpu_ms"])[: a.threads]
    for tid in busiest:
        p = per[tid]
        samples = p["run"] + p["wait"] or 1
        print("\n== thread %d %s: %.1f s of processor time, %.0f%% of its samples waiting" % (tid, kind(tid), threads[tid]["cpu_ms"] / 1000.0, 100.0 * p["wait"] / samples))
        print("   waited in:")
        for fn, n in p["waits"].most_common(6):
            print("   %6d  %s" % (n, short(fn)))
        print("   the waits were called from:")
        for fn, n in p["wait_by"].most_common(a.top // 2 or 10):
            print("   %6d  %s" % (n, short(fn)))
        print("   running, by function (host's, or the title's page):")
        for fn, n in p["run_by"].most_common(a.top // 2 or 10):
            print("   %6d  %s" % (n, short(fn)))
        print("   host functions anywhere on the stack (inclusive):")
        for fn, n in p["incl"].most_common(a.top):
            print("   %6d  %s" % (n, short(fn)))


if __name__ == "__main__":
    sys.exit(main())
