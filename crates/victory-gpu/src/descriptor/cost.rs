//! What the driver calls of the views step cost on this PC's card, on one
//! thread and on twelve at once (the list threads, `VICTORY_THIN`): views
//! made into the shader-visible heap and into one the card does not see,
//! descriptors copied from there, and what our own making of a slot adds.
//! Release build:
//! `cargo test --release -p victory-gpu --lib descriptor::cost -- --ignored --nocapture --test-threads=1`.
//!
//! Each line says the nanoseconds a call took on each thread (its wall
//! time over its calls), the calls a microsecond all threads made together,
//! and how much of the threads' time they were on the processor (their
//! cycles over the time-stamp counter's ticks, which Windows counts the
//! cycles in): a driver that serializes its threads shows a low share and
//! no more calls together than one thread alone.

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use crate::insight::lists::{thread_cycles, ticks};

/// Calls a thread makes of each kind.
const CALLS: u32 = 100_000;
/// Slots each thread writes, over and over (as a list's dynamic slots).
const SLOTS: u32 = 4096;
/// The list threads.
const THREADS: u32 = 12;

struct Heaps {
    visible: ID3D12DescriptorHeap,
    cpu: ID3D12DescriptorHeap,
    step: usize,
}

impl Heaps {
    fn visible_at(&self, i: u32) -> D3D12_CPU_DESCRIPTOR_HANDLE {
        // SAFETY: a live heap.
        let start = unsafe { self.visible.GetCPUDescriptorHandleForHeapStart() }.ptr;
        D3D12_CPU_DESCRIPTOR_HANDLE { ptr: start + i as usize * self.step }
    }

    fn cpu_at(&self, i: u32) -> D3D12_CPU_DESCRIPTOR_HANDLE {
        // SAFETY: a live heap.
        let start = unsafe { self.cpu.GetCPUDescriptorHandleForHeapStart() }.ptr;
        D3D12_CPU_DESCRIPTOR_HANDLE { ptr: start + i as usize * self.step }
    }
}

/// What one thread needs: a texture with levels, a buffer, both its own.
struct Own {
    texture: ID3D12Resource,
    buffer: ID3D12Resource,
}

fn committed(device: &ID3D12Device, desc: &D3D12_RESOURCE_DESC) -> ID3D12Resource {
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: plain resource creation with valid descriptions.
    unsafe {
        device
            .CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, desc, D3D12_RESOURCE_STATE_COMMON, None, &mut made)
            .expect("a resource");
    }
    made.expect("a resource")
}

fn own(device: &ID3D12Device) -> Own {
    let texture = committed(
        device,
        &D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 1024,
            Height: 1024,
            DepthOrArraySize: 1,
            MipLevels: 11,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..Default::default()
        },
    );
    let buffer = committed(
        device,
        &D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: 16 << 20,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..Default::default()
        },
    );
    Own { texture, buffer }
}

fn texture_srv() -> D3D12_SHADER_RESOURCE_VIEW_DESC {
    D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: DXGI_FORMAT_R8G8B8A8_UNORM,
        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_SRV { MostDetailedMip: 0, MipLevels: u32::MAX, PlaneSlice: 0, ResourceMinLODClamp: 0.0 },
        },
    }
}

fn buffer_srv(first: u64) -> D3D12_SHADER_RESOURCE_VIEW_DESC {
    D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: DXGI_FORMAT_UNKNOWN,
        ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Buffer: D3D12_BUFFER_SRV { FirstElement: first, NumElements: 4096, StructureByteStride: 16, Flags: D3D12_BUFFER_SRV_FLAG_NONE },
        },
    }
}

fn buffer_uav(first: u64) -> D3D12_UNORDERED_ACCESS_VIEW_DESC {
    D3D12_UNORDERED_ACCESS_VIEW_DESC {
        Format: DXGI_FORMAT_R32_TYPELESS,
        ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
        Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
            Buffer: D3D12_BUFFER_UAV {
                FirstElement: first,
                NumElements: 16384,
                StructureByteStride: 0,
                CounterOffsetInBytes: 0,
                Flags: D3D12_BUFFER_UAV_FLAG_RAW,
            },
        },
    }
}

/// What a thread did: its wall ticks and its cycles, for `calls` calls.
#[derive(Clone, Copy, Default)]
struct Took {
    ticks: u64,
    cycles: u64,
    calls: u64,
}

/// Runs `work` on `threads` threads at once (each with its index), and
/// says what it cost.
fn run(what: &str, threads: u32, ns_tick: f64, work: &(dyn Fn(u32) -> u64 + Sync)) -> (f64, f64) {
    let barrier = std::sync::Barrier::new(threads as usize);
    let began = std::time::Instant::now();
    let took: Vec<Took> = std::thread::scope(|s| {
        let handles: Vec<_> = (0..threads)
            .map(|t| {
                let barrier = &barrier;
                s.spawn(move || {
                    barrier.wait();
                    let (t0, c0) = (ticks(), thread_cycles());
                    let calls = work(t);
                    let (t1, c1) = (ticks(), thread_cycles());
                    Took { ticks: t1 - t0, cycles: c1 - c0, calls }
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().expect("a thread")).collect()
    });
    let wall = began.elapsed().as_nanos() as f64;
    let ticks: u64 = took.iter().map(|t| t.ticks).sum();
    let cycles: u64 = took.iter().map(|t| t.cycles).sum();
    let calls: u64 = took.iter().map(|t| t.calls).sum();
    let per_call = ticks as f64 * ns_tick / calls as f64;
    let on_cpu = cycles as f64 / ticks as f64;
    println!(
        "{what:<52} threads={threads:>2} ns_call={per_call:>8.1} calls_per_us={:>7.2} on_cpu={on_cpu:.2}",
        calls as f64 / wall * 1000.0
    );
    (per_call, on_cpu)
}

/// Our own path for a table's slot made from a view the list made before
/// (`HostHeap::make_listed`), on 1 and 12 threads, each with views of its
/// own of the same 64 records (buffer views of one title buffer, whose host
/// copy all threads' slots show): with the slot's own hold on the host
/// resource, and without (`VICTORY_LIST_HOLDS`, on a heap whose dynamic
/// slots no shader picks).
#[test]
#[ignore]
fn bench_slots_made_from_a_lists_views() {
    use super::View;
    use super::host::{HostHeap, ListViews};
    const RECORDS: usize = 64;
    let Some(heap) = HostHeap::new(false, 1_245_184) else { return };
    let ns_tick = {
        let (t0, i0) = (ticks(), std::time::Instant::now());
        std::thread::sleep(std::time::Duration::from_millis(100));
        i0.elapsed().as_nanos() as f64 / (ticks() - t0) as f64
    };
    let memory = vec![0u64; 1 << 15];
    let address = (memory.as_ptr() as u64).next_multiple_of(4096);
    let records: Vec<[u32; 3]> = (0..RECORDS as u32)
        .map(|k| {
            let resource: [u32; 14] = [1, 0, 0, 0, 0x2_0000, 0, 1, 1 | 1 << 16, 0, 1, 0, 1, 0, 0];
            let mut desc = [0u32; 16];
            desc[..10].copy_from_slice(&[12, 1, 5768, 0, k * 64, 0, 64, 0, 0, 0]);
            (desc[10], desc[11]) = (address as u32, (address >> 32) as u32);
            let mut at = [0u32; 8];
            super::record_for_tests(at.as_mut_ptr() as u64, View::Placed(false, resource, desc));
            [at[0], at[1], at[2]]
        })
        .collect();
    let firsts: Vec<u32> = (0..THREADS).map(|_| heap.dynamic(SLOTS).expect("dynamic slots")).collect();
    // (The slot's own hold first, as before; the other warm after it.)
    for held in [false, true] {
        let work = |t: u32| {
            let mut views = ListViews::new(held).expect("a heap for a list's views");
            for i in 0..CALLS {
                let words = records[i as usize % RECORDS];
                std::hint::black_box(heap.make_listed(&mut views, 1, words, firsts[t as usize] + i % SLOTS));
            }
            u64::from(CALLS)
        };
        let what = if held { "slot from the list's views, no hold of its own" } else { "slot from the list's views, held (as before)" };
        let (one, _) = run(what, 1, ns_tick, &work);
        let (many, on_cpu) = run(what, THREADS, ns_tick, &work);
        println!("    {:.1}x the time a call on {THREADS} threads, on the processor {:.0} %", many / one, on_cpu * 100.0);
    }
}

/// Dynamic slots given back made null (`HostHeap::null_given_back`), in
/// runs of a table's 9 and of 64, on 1 and 12 threads; and a slot of a table
/// in place found made and unchanged (`HostHeap::current`), 64 of them a
/// draw.
#[test]
#[ignore]
fn bench_slots_given_back_and_checked() {
    use super::View;
    use super::host::HostHeap;
    let Some(heap) = HostHeap::new(false, 4096) else { return };
    let ns_tick = {
        let (t0, i0) = (ticks(), std::time::Instant::now());
        std::thread::sleep(std::time::Duration::from_millis(100));
        i0.elapsed().as_nanos() as f64 / (ticks() - t0) as f64
    };
    let firsts: Vec<u32> = (0..THREADS).map(|_| heap.dynamic(SLOTS).expect("dynamic slots")).collect();
    for run_of in [9u32, 64] {
        let work = |t: u32| {
            let runs = CALLS / run_of;
            for i in 0..runs {
                heap.null_given_back(firsts[t as usize] + (i * run_of) % (SLOTS - run_of), run_of);
            }
            u64::from(runs * run_of)
        };
        let what = format!("dynamic slots given back made null, runs of {run_of} (a slot)");
        let (one, _) = run(&what, 1, ns_tick, &work);
        let (many, on_cpu) = run(&what, THREADS, ns_tick, &work);
        println!("    {:.1}x the time a slot on {THREADS} threads, on the processor {:.0} %", many / one, on_cpu * 100.0);
    }
    // Title slots made from records of buffer views, then asked of again.
    let memory = vec![0u64; 1 << 15];
    let address = (memory.as_ptr() as u64).next_multiple_of(4096);
    let mut records = vec![[0u32; 8]; 64];
    for (k, at) in records.iter_mut().enumerate() {
        let resource: [u32; 14] = [1, 0, 0, 0, 0x2_0000, 0, 1, 1 | 1 << 16, 0, 1, 0, 1, 0, 0];
        let mut desc = [0u32; 16];
        desc[..10].copy_from_slice(&[12, 1, 5768, 0, k as u32 * 64, 0, 64, 0, 0, 0]);
        (desc[10], desc[11]) = (address as u32, (address >> 32) as u32);
        super::record_for_tests(at.as_mut_ptr() as u64, View::Placed(false, resource, desc));
        assert!(heap.mirror(k as u32, at.as_ptr() as u64, true).is_some());
    }
    let work = |_: u32| {
        let mut current = 0u64;
        for i in 0..CALLS {
            let k = (i % 64) as usize;
            current += u64::from(heap.current(k as u32, records[k].as_ptr() as u64));
        }
        assert_eq!(current, u64::from(CALLS));
        u64::from(CALLS)
    };
    let what = "a slot of a table in place made and unchanged";
    let (one, _) = run(what, 1, ns_tick, &work);
    let (many, _) = run(what, THREADS, ns_tick, &work);
    println!("    {:.1}x the time a slot on {THREADS} threads; mirror's look at it instead:", many / one);
    let work = |_: u32| {
        for i in 0..CALLS {
            let k = (i % 64) as usize;
            std::hint::black_box(heap.mirror(k as u32, records[k].as_ptr() as u64, true));
        }
        u64::from(CALLS)
    };
    let what = "the same slot through mirror (the title's views read)";
    run(what, 1, ns_tick, &work);
    run(what, THREADS, ns_tick, &work);
    // A heap for a list's views made and let go, against one from the pool.
    let Some(host) = crate::host::host() else { return };
    let began = std::time::Instant::now();
    for _ in 0..200 {
        // SAFETY: plain heap creation.
        drop(unsafe {
            host.device.CreateDescriptorHeap::<ID3D12DescriptorHeap>(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                NumDescriptors: 8192,
                ..Default::default()
            })
        });
    }
    println!("a heap of 8192 views the card does not see made and let go: {:.1} us", began.elapsed().as_secs_f64() * 1e6 / 200.0);
}

#[test]
#[ignore]
fn bench_views_made_and_copied_on_threads() {
    let Some(host) = crate::host::host() else { return };
    let device = &host.device;
    // SAFETY: plain heap creation and queries.
    let heaps = unsafe {
        let make = |count: u32, flags| -> ID3D12DescriptorHeap {
            device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                    NumDescriptors: count,
                    Flags: flags,
                    NodeMask: 0,
                })
                .expect("a heap")
        };
        Heaps {
            // As big as the host view heap (`probe_view_limit`: 1,000,000).
            visible: make(1_000_000, D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE),
            cpu: make(THREADS * SLOTS * 2, D3D12_DESCRIPTOR_HEAP_FLAG_NONE),
            step: device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize,
        }
    };
    let owns: Vec<Own> = (0..THREADS).map(|_| own(device)).collect();
    let upload = host.upload_buffer(16 << 20).expect("an upload buffer").0;
    // SAFETY: a live buffer.
    let upload_gpu = unsafe { upload.GetGPUVirtualAddress() };
    // The nanoseconds a tick, over a tenth of a second.
    let ns_tick = {
        let (t0, i0) = (ticks(), std::time::Instant::now());
        std::thread::sleep(std::time::Duration::from_millis(100));
        i0.elapsed().as_nanos() as f64 / (ticks() - t0) as f64
    };
    let at = |t: u32, i: u32| t * SLOTS + i % SLOTS;
    // The cpu-only heap's slots of a thread: its made views (first half),
    // and its staged slot (`staged`).
    let cpu_view = |t: u32, i: u32| heaps.cpu_at(t * SLOTS + i % SLOTS);
    // Every thread's views made once into its cpu-only slots, for the copies.
    for t in 0..THREADS {
        for i in 0..SLOTS {
            // SAFETY: live resources and heap slots.
            unsafe { device.CreateShaderResourceView(&owns[t as usize].texture, Some(&texture_srv()), cpu_view(t, i)) };
        }
    }
    let srv_texture_visible = |t: u32| {
        let texture = &owns[t as usize].texture;
        for i in 0..CALLS {
            // SAFETY: as above.
            unsafe { device.CreateShaderResourceView(texture, Some(&texture_srv()), heaps.visible_at(at(t, i))) };
        }
        u64::from(CALLS)
    };
    let srv_texture_shared = |t: u32| {
        let texture = &owns[0].texture;
        for i in 0..CALLS {
            // SAFETY: as above.
            unsafe { device.CreateShaderResourceView(texture, Some(&texture_srv()), heaps.visible_at(at(t, i))) };
        }
        u64::from(CALLS)
    };
    let srv_texture_cpu = |t: u32| {
        let texture = &owns[t as usize].texture;
        for i in 0..CALLS {
            // SAFETY: as above.
            unsafe {
                device.CreateShaderResourceView(texture, Some(&texture_srv()), heaps.cpu_at(THREADS * SLOTS + at(t, i)))
            };
        }
        u64::from(CALLS)
    };
    let srv_buffer_visible = |t: u32| {
        let buffer = &owns[t as usize].buffer;
        for i in 0..CALLS {
            // SAFETY: as above; the range lies in the buffer.
            unsafe {
                device.CreateShaderResourceView(buffer, Some(&buffer_srv(u64::from(i % 64) * 4096)), heaps.visible_at(at(t, i)))
            };
        }
        u64::from(CALLS)
    };
    let uav_buffer_visible = |t: u32| {
        let buffer = &owns[t as usize].buffer;
        for i in 0..CALLS {
            // SAFETY: as above.
            unsafe {
                device.CreateUnorderedAccessView(
                    buffer,
                    None::<&ID3D12Resource>,
                    Some(&buffer_uav(u64::from(i % 64) * 16384)),
                    heaps.visible_at(at(t, i)),
                )
            };
        }
        u64::from(CALLS)
    };
    let uav_texture_visible = |t: u32| {
        let texture = &owns[t as usize].texture;
        for i in 0..CALLS {
            // SAFETY: as above (the texture's own view of level 0).
            unsafe {
                device.CreateUnorderedAccessView(texture, None::<&ID3D12Resource>, None, heaps.visible_at(at(t, i)))
            };
        }
        u64::from(CALLS)
    };
    let cbv_visible = |t: u32| {
        for i in 0..CALLS {
            let desc = D3D12_CONSTANT_BUFFER_VIEW_DESC {
                BufferLocation: upload_gpu + u64::from(i % 4096) * 256,
                SizeInBytes: 256,
            };
            // SAFETY: as above; the range lies in the upload buffer.
            unsafe { device.CreateConstantBufferView(Some(&desc), heaps.visible_at(at(t, i))) };
        }
        u64::from(CALLS)
    };
    let null_visible = |t: u32| {
        for i in 0..CALLS {
            // SAFETY: a null view with a description is allowed.
            unsafe {
                device.CreateShaderResourceView(None::<&ID3D12Resource>, Some(&texture_srv()), heaps.visible_at(at(t, i)))
            };
        }
        u64::from(CALLS)
    };
    let copy_one = |t: u32| {
        for i in 0..CALLS {
            // SAFETY: slots of live heaps.
            unsafe {
                device.CopyDescriptorsSimple(1, heaps.visible_at(at(t, i)), cpu_view(t, i), D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV)
            };
        }
        u64::from(CALLS)
    };
    let copy_eight = |t: u32| {
        for i in 0..CALLS / 8 {
            let i = (i * 8) % (SLOTS - 8);
            // SAFETY: as above.
            unsafe {
                device.CopyDescriptorsSimple(8, heaps.visible_at(at(t, i)), cpu_view(t, i), D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV)
            };
        }
        u64::from(CALLS / 8 * 8)
    };
    // `HostHeap::make_at`'s way (`staged`): made in the thread's slot of a
    // heap the card does not see, then copied to the heap's slot.
    let staged_then_copied = |t: u32| {
        let texture = &owns[t as usize].texture;
        let staged = heaps.cpu_at(THREADS * SLOTS + t);
        for i in 0..CALLS {
            // SAFETY: as above.
            unsafe {
                device.CreateShaderResourceView(texture, Some(&texture_srv()), staged);
                device.CopyDescriptorsSimple(1, heaps.visible_at(at(t, i)), staged, D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV);
            }
        }
        u64::from(CALLS)
    };
    // What `HostHeap::keep` does to the resource a slot shows: a reference
    // taken and one let go, of a texture all threads view.
    let reference = |_: u32| {
        for _ in 0..CALLS {
            std::hint::black_box(owns[0].texture.clone());
        }
        u64::from(CALLS)
    };
    println!("ns a tick {ns_tick:.4}");
    let all: [(&str, &(dyn Fn(u32) -> u64 + Sync)); 12] = [
        ("CreateShaderResourceView texture -> visible", &srv_texture_visible),
        ("CreateShaderResourceView one texture -> visible", &srv_texture_shared),
        ("CreateShaderResourceView texture -> cpu-only", &srv_texture_cpu),
        ("CreateShaderResourceView buffer -> visible", &srv_buffer_visible),
        ("CreateUnorderedAccessView buffer -> visible", &uav_buffer_visible),
        ("CreateUnorderedAccessView texture -> visible", &uav_texture_visible),
        ("CreateConstantBufferView -> visible", &cbv_visible),
        ("CreateShaderResourceView null -> visible", &null_visible),
        ("CopyDescriptorsSimple 1 cpu-only -> visible", &copy_one),
        ("CopyDescriptorsSimple 8 cpu-only -> visible (each)", &copy_eight),
        ("made staged and copied (make_at)", &staged_then_copied),
        ("AddRef and Release of one texture", &reference),
    ];
    for (what, work) in all {
        let (one, _) = run(what, 1, ns_tick, work);
        let (many, on_cpu) = run(what, THREADS, ns_tick, work);
        println!("    {:.1}x the time a call on {THREADS} threads, on the processor {:.0} %", many / one, on_cpu * 100.0);
    }
    // The same while another thread makes host resources and lets them go,
    // as the title's first uses of textures and buffers do beside the list
    // threads (host copies made in `hosted`, `crate::shadow`): whether view
    // creation or the copies wait for the driver's resource creation.
    let stop = std::sync::atomic::AtomicBool::new(false);
    let made = std::sync::atomic::AtomicU64::new(0);
    std::thread::scope(|s| {
        s.spawn(|| {
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                drop(own(device));
                made.fetch_add(2, std::sync::atomic::Ordering::Relaxed);
            }
        });
        let began = std::time::Instant::now();
        for (what, work) in [
            ("CreateShaderResourceView texture -> visible", &srv_texture_visible as &(dyn Fn(u32) -> u64 + Sync)),
            ("CreateShaderResourceView buffer -> visible", &srv_buffer_visible),
            ("CopyDescriptorsSimple 1 cpu-only -> visible", &copy_one),
            ("made staged and copied (make_at)", &staged_then_copied),
        ] {
            let what = format!("{what}, resources made beside");
            let (one, _) = run(&what, 1, ns_tick, work);
            let (many, on_cpu) = run(&what, THREADS, ns_tick, work);
            println!("    {:.1}x the time a call on {THREADS} threads, on the processor {:.0} %", many / one, on_cpu * 100.0);
        }
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        let made = made.load(std::sync::atomic::Ordering::Relaxed);
        println!(
            "resources made and let go beside: {made} in {:.0} ms ({:.0} us each)",
            began.elapsed().as_secs_f64() * 1000.0,
            began.elapsed().as_secs_f64() * 1e6 / made.max(1) as f64
        );
    });
    // SAFETY: a plain query.
    assert!(unsafe { device.GetDeviceRemovedReason() }.is_ok());
}

/// Round 6, option C: what a copy of a buffer view's own bytes costs
/// (`crate::shadow::exact`, made on a list thread inside the views step:
/// `Host::shared_buffer`, a committed buffer in the PC's memory made not
/// resident, `MakeResident`, the wait until it is mapped (`mapped`: a lock
/// of its own and a copy queue's round trip), `Map`; then its bytes written
/// the first time, a view made of it, and the buffer let go), phase by
/// phase, on 1 thread and on 12 at once; beside it the same bytes put at an
/// offset of one buffer made before (a ring), with a view made there.
#[test]
#[ignore]
fn bench_exact_copies_made() {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    const PHASES: usize = 7;
    const NAMES: [&str; PHASES] = ["create", "MakeResident", "mapped (lock + copy queue)", "Map", "bytes written first", "view", "let go"];
    let Some(host) = crate::host::host() else { return };
    let device = &host.device;
    let ns_tick = {
        let (t0, i0) = (ticks(), std::time::Instant::now());
        std::thread::sleep(std::time::Duration::from_millis(100));
        i0.elapsed().as_nanos() as f64 / (ticks() - t0) as f64
    };
    // SAFETY: plain heap creation and queries.
    let (cpu, step) = unsafe {
        (
            device
                .CreateDescriptorHeap::<ID3D12DescriptorHeap>(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                    NumDescriptors: THREADS * 64,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_NONE,
                    NodeMask: 0,
                })
                .expect("a heap"),
            device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize,
        )
    };
    // SAFETY: a live heap.
    let cpu_start = unsafe { cpu.GetCPUDescriptorHandleForHeapStart() }.ptr;
    let slot = |t: u32, i: u32| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu_start + (t * 64 + i % 64) as usize * step };
    let raw = |first: u64, bytes: u64| D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: DXGI_FORMAT_R32_TYPELESS,
        ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Buffer: D3D12_BUFFER_SRV {
                FirstElement: first / 4,
                NumElements: (bytes / 4) as u32,
                StructureByteStride: 0,
                Flags: D3D12_BUFFER_SRV_FLAG_RAW,
            },
        },
    };
    let source = vec![0x5au8; 1 << 20];
    for (bytes, per_thread) in [(4096u64, 60u32), (65536, 60), (1 << 20, 20)] {
        for (threads, waited) in [(1u32, true), (THREADS, true), (1, false), (THREADS, false)] {
            let wall: [AtomicU64; PHASES] = [const { AtomicU64::new(0) }; PHASES];
            let cyc: [AtomicU64; PHASES] = [const { AtomicU64::new(0) }; PHASES];
            let made = AtomicU64::new(0);
            let work = |t: u32| -> u64 {
                let mut n = 0;
                for i in 0..per_thread {
                    let mut lap = (ticks(), thread_cycles());
                    let mut mark = |p: usize| {
                        let now = (ticks(), thread_cycles());
                        wall[p].fetch_add(now.0 - lap.0, Relaxed);
                        cyc[p].fetch_add(now.1.saturating_sub(lap.1), Relaxed);
                        lap = (ticks(), thread_cycles());
                    };
                    let heap = D3D12_HEAP_PROPERTIES {
                        Type: D3D12_HEAP_TYPE_CUSTOM,
                        CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_BACK,
                        MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
                        ..Default::default()
                    };
                    let desc = D3D12_RESOURCE_DESC {
                        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                        Width: bytes,
                        Height: 1,
                        DepthOrArraySize: 1,
                        MipLevels: 1,
                        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                        ..Default::default()
                    };
                    let flags = if waited { D3D12_HEAP_FLAG_CREATE_NOT_RESIDENT } else { D3D12_HEAP_FLAG_NONE };
                    let mut buffer: Option<ID3D12Resource> = None;
                    // SAFETY: plain creation of a CPU-visible buffer.
                    unsafe { device.CreateCommittedResource(&heap, flags, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut buffer) }
                        .expect("a buffer");
                    let buffer = buffer.expect("a buffer");
                    mark(0);
                    if waited {
                        let pageable: ID3D12Pageable = windows::core::Interface::cast(&buffer).expect("pageable");
                        // SAFETY: a live buffer of the device's.
                        unsafe { device.MakeResident(&[Some(pageable)]) }.expect("resident");
                    }
                    mark(1);
                    if waited {
                        crate::host::mapped(device).expect("mapped");
                    }
                    mark(2);
                    let mut data = std::ptr::null_mut();
                    // SAFETY: a CPU-visible buffer.
                    unsafe { buffer.Map(0, None, Some(&mut data)) }.expect("a mapping");
                    mark(3);
                    // SAFETY: the mapping holds `bytes` bytes.
                    unsafe { std::ptr::copy_nonoverlapping(source.as_ptr(), data.cast::<u8>(), bytes as usize) };
                    mark(4);
                    // SAFETY: a live buffer and a slot of the heap.
                    unsafe { device.CreateShaderResourceView(&buffer, Some(&raw(0, bytes)), slot(t, i)) };
                    mark(5);
                    drop(buffer);
                    mark(6);
                    n += 1;
                }
                made.fetch_add(n, Relaxed);
                n
            };
            let what = format!(
                "exact copy of {} KiB, {}",
                bytes >> 10,
                if waited { "waited resident (as now)" } else { "resident at creation" }
            );
            let (per, on) = run(&what, threads, ns_tick, &work);
            let n = made.load(Relaxed) as f64;
            let line: Vec<String> = (0..PHASES)
                .map(|p| {
                    let w = wall[p].load(Relaxed) as f64 * ns_tick / 1e3 / n;
                    let c = cyc[p].load(Relaxed) as f64 / wall[p].load(Relaxed).max(1) as f64;
                    format!("{} {w:.0} us ({:.0} % on cpu)", NAMES[p], c * 100.0)
                })
                .collect();
            println!("    {:.0} us a copy, on the processor {:.0} %: {}", per / 1e3, on * 100.0, line.join("; "));
        }
    }
    // The same bytes into a ring made before (one buffer, mapped and written
    // through once), and a view at their offset.
    const RING: u64 = 64 << 20;
    let (ring, ring_data) = host.shared_buffer(u64::from(THREADS) * RING).expect("a ring");
    // SAFETY: the mapping holds all of it; written through once.
    unsafe { std::ptr::write_bytes(ring_data, 0, (u64::from(THREADS) * RING) as usize) };
    let ring_at = ring_data as usize;
    for bytes in [4096u64, 65536] {
        let work = |t: u32| -> u64 {
            let base = u64::from(t) * RING;
            for i in 0..20_000u64 {
                let at = base + (i * bytes) % (RING - bytes);
                // SAFETY: inside the ring's mapping, this thread's part.
                unsafe { std::ptr::copy_nonoverlapping(source.as_ptr(), (ring_at as *mut u8).add(at as usize), bytes as usize) };
                // SAFETY: a live buffer and a slot of the heap.
                unsafe { device.CreateShaderResourceView(&ring, Some(&raw(at, bytes)), slot(t, i as u32)) };
            }
            20_000
        };
        let what = format!("ring: {} KiB written, view at offset", bytes >> 10);
        let (one, _) = run(&what, 1, ns_tick, &work);
        let (many, on) = run(&what, THREADS, ns_tick, &work);
        println!("    {:.2} us / {:.2} us a copy on 1 / {THREADS} threads, on the processor {:.0} %", one / 1e3, many / 1e3, on * 100.0);
    }
    // SAFETY: a plain query.
    assert!(unsafe { device.GetDeviceRemovedReason() }.is_ok());
}

/// Round 6, option C: the same buffers as `bench_exact_copies_made`, placed
/// in a block of the PC's memory made before (a custom heap, write-back,
/// made resident once), each mapped, written, viewed and let go; and the
/// 64 KiB ones handed out again from a list of spare ones (recycled: no
/// driver call but the view).
#[test]
#[ignore]
fn bench_exact_copies_placed_or_recycled() {
    use std::sync::Mutex;
    let Some(host) = crate::host::host() else { return };
    let device = &host.device;
    let ns_tick = {
        let (t0, i0) = (ticks(), std::time::Instant::now());
        std::thread::sleep(std::time::Duration::from_millis(100));
        i0.elapsed().as_nanos() as f64 / (ticks() - t0) as f64
    };
    // SAFETY: plain heap creation and queries.
    let (cpu, step) = unsafe {
        (
            device
                .CreateDescriptorHeap::<ID3D12DescriptorHeap>(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                    NumDescriptors: THREADS * 64,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_NONE,
                    NodeMask: 0,
                })
                .expect("a heap"),
            device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize,
        )
    };
    // SAFETY: a live heap.
    let cpu_start = unsafe { cpu.GetCPUDescriptorHandleForHeapStart() }.ptr;
    let slot = |t: u32, i: u32| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu_start + (t * 64 + i % 64) as usize * step };
    let raw = |bytes: u64| D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: DXGI_FORMAT_R32_TYPELESS,
        ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Buffer: D3D12_BUFFER_SRV { FirstElement: 0, NumElements: (bytes / 4) as u32, StructureByteStride: 0, Flags: D3D12_BUFFER_SRV_FLAG_RAW },
        },
    };
    let desc = |bytes: u64| D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: bytes,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        ..Default::default()
    };
    const BLOCK: u64 = 64 << 20;
    const PER_THREAD: u32 = 60;
    // A block for each thread: placed pieces of 64 KiB.
    let blocks: Vec<ID3D12Heap> = (0..THREADS)
        .map(|_| {
            let mut heap: Option<ID3D12Heap> = None;
            // SAFETY: plain creation.
            unsafe {
                device
                    .CreateHeap(
                        &D3D12_HEAP_DESC {
                            SizeInBytes: BLOCK,
                            Properties: D3D12_HEAP_PROPERTIES {
                                Type: D3D12_HEAP_TYPE_CUSTOM,
                                CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_BACK,
                                MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
                                ..Default::default()
                            },
                            Alignment: 0,
                            Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
                        },
                        &mut heap,
                    )
                    .expect("a block")
            };
            heap.expect("a block")
        })
        .collect();
    let source = vec![0x5au8; 1 << 16];
    for bytes in [4096u64, 65536] {
        let work = |t: u32| -> u64 {
            for i in 0..PER_THREAD {
                let mut made: Option<ID3D12Resource> = None;
                // SAFETY: a piece of this thread's block, nobody else's now.
                unsafe {
                    device
                        .CreatePlacedResource(&blocks[t as usize], u64::from(i) * 65536, &desc(bytes), D3D12_RESOURCE_STATE_COMMON, None, &mut made)
                        .expect("placed");
                }
                let made = made.expect("placed");
                let mut data = std::ptr::null_mut();
                // SAFETY: a CPU-visible buffer of `bytes` bytes, a slot of the heap.
                unsafe {
                    made.Map(0, None, Some(&mut data)).expect("a mapping");
                    std::ptr::copy_nonoverlapping(source.as_ptr(), data.cast::<u8>(), bytes as usize);
                    device.CreateShaderResourceView(&made, Some(&raw(bytes)), slot(t, i));
                }
                drop(made);
            }
            u64::from(PER_THREAD)
        };
        let what = format!("placed in a block made before, {} KiB", bytes >> 10);
        let (one, _) = run(&what, 1, ns_tick, &work);
        let (many, on) = run(&what, THREADS, ns_tick, &work);
        println!("    {:.0} us / {:.0} us a copy on 1 / {THREADS} threads, on the processor {:.0} %", one / 1e3, many / 1e3, on * 100.0);
    }
    // Recycled: 64 KiB buffers made once, handed out and given back.
    let spare: Mutex<Vec<(ID3D12Resource, usize)>> = Mutex::new(
        (0..THREADS * 4)
            .map(|_| {
                let (b, d) = host.shared_buffer(65536).expect("a buffer");
                (b, d as usize)
            })
            .collect(),
    );
    let work = |t: u32| -> u64 {
        for i in 0..20_000u32 {
            let (b, d) = spare.lock().unwrap().pop().expect("a spare");
            // SAFETY: the mapping holds 64 KiB; a live buffer and a slot.
            unsafe {
                std::ptr::copy_nonoverlapping(source.as_ptr(), d as *mut u8, 4096);
                device.CreateShaderResourceView(&b, Some(&raw(4096)), slot(t, i));
            }
            spare.lock().unwrap().push((b, d));
        }
        20_000
    };
    let (one, _) = run("recycled 64 KiB buffer, 4 KiB written, view", 1, ns_tick, &work);
    let (many, on) = run("recycled 64 KiB buffer, 4 KiB written, view", THREADS, ns_tick, &work);
    println!("    {:.2} us / {:.2} us a copy on 1 / {THREADS} threads, on the processor {:.0} %", one / 1e3, many / 1e3, on * 100.0);
}

/// Round 6, option C: copies of single views' bytes asked of
/// `crate::shadow::exact` itself, at ring positions that move on (each asked
/// for once and let go, as the title's views at ring positions are), on 1
/// thread and on 12 at once, two rounds (the second without the first's
/// start). Run it once as the package has it (`VICTORY_EXACT_RECYCLE` and
/// `VICTORY_EXACT_RELEASE_ASIDE` on) and once with both `=0` (as before):
/// `cargo test --release -p victory-gpu --lib descriptor::cost::bench_exact_copies_asked -- --ignored --nocapture`.
#[test]
#[ignore]
fn bench_exact_copies_asked() {
    use crate::shadow::{EXACT_TOTALS, exact, exact_count as at};
    use std::sync::atomic::Ordering::Relaxed;
    const PER_THREAD: u64 = 400;
    if crate::host::host().is_none() {
        return;
    }
    let ns_tick = {
        let (t0, i0) = (ticks(), std::time::Instant::now());
        std::thread::sleep(std::time::Duration::from_millis(100));
        i0.elapsed().as_nanos() as f64 / (ticks() - t0) as f64
    };
    println!(
        "VICTORY_EXACT_RECYCLE={:?} VICTORY_EXACT_RELEASE_ASIDE={:?}",
        std::env::var("VICTORY_EXACT_RECYCLE").ok(),
        std::env::var("VICTORY_EXACT_RELEASE_ASIDE").ok()
    );
    let mut round = 0u64;
    for threads in [1, THREADS, 1, THREADS] {
        round += 1;
        // Addresses of our own, a new range each round: nothing is read there.
        let base = 0x7a00_0000_0000u64 + (round << 36);
        let before = EXACT_TOTALS.each_ref().map(|c| c.load(Relaxed));
        let work = |t: u32| -> u64 {
            let mine = base + (u64::from(t) << 30);
            for i in 0..PER_THREAD {
                drop(exact(mine + i * 4096, 300, false));
            }
            PER_THREAD
        };
        let what = format!("exact copies asked, round {round}");
        let (per, on) = run(&what, threads, ns_tick, &work);
        let after = EXACT_TOTALS.each_ref().map(|c| c.load(Relaxed));
        let grew = |i: usize| after[i] - before[i];
        println!(
            "    {:.1} us a copy, on the processor {:.0} %: {} made, {} in spares, {} let go",
            per / 1e3,
            on * 100.0,
            grew(at::MADE),
            grew(at::REUSED),
            grew(at::LET_GO)
        );
    }
}
