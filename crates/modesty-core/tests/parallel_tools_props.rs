//! Randomized property tests for the parallel tool-call wave planner.
//!
//! 1,000 generated batches of 1..20 mixed read-only, file-write,
//! global-side-effect, and multi-server MCP calls verify permutation,
//! serial isolation, per-server ordering, and read/write path hazards.

#![allow(unexpected_cfgs)]

use modesty_core::parallel_tools::{
    paths_overlap, plan_tool_batch_waves, BatchCallDescriptor, ToolBatchWave, ToolMutability,
};
use std::path::PathBuf;

struct Rng {
    state: u64,
}

impl Rng {
    fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next_u64() % n.max(1)
    }
}

fn random_path(rng: &mut Rng) -> PathBuf {
    let paths = [
        "/work/a.txt",
        "/work/b.txt",
        "/work/sub/c.txt",
        "/work/sub",
        "/work/other.txt",
    ];
    PathBuf::from(paths[rng.below(paths.len() as u64) as usize])
}

fn random_descriptor(rng: &mut Rng, index: usize) -> BatchCallDescriptor {
    let kind = rng.below(10);
    // Loop-blocked calls are short-circuited before execution and the planner
    // treats them like read-only fast-fails; only generate that flag for
    // genuinely read-only descriptors so mutations stay serialized.
    let loop_blocked = kind <= 3 && rng.below(20) == 0;
    match kind {
        0..=3 => {
            let path2 = random_path(rng);
            let file_read = rng.below(5) != 0;
            if file_read {
                BatchCallDescriptor {
                    index,
                    tool_name: "read_file".to_string(),
                    mutability: ToolMutability::ReadOnly,
                    target_path: Some(path2),
                    is_file_read: true,
                    plugin: None,
                    loop_blocked,
                }
            } else {
                BatchCallDescriptor {
                    index,
                    tool_name: "web_search".to_string(),
                    mutability: ToolMutability::ReadOnly,
                    target_path: None,
                    is_file_read: false,
                    plugin: None,
                    loop_blocked,
                }
            }
        }
        4..=5 => BatchCallDescriptor {
            index,
            tool_name: "write_file".to_string(),
            mutability: ToolMutability::FileWrite,
            target_path: Some(random_path(rng)),
            is_file_read: false,
            plugin: None,
            loop_blocked,
        },
        6..=9 => {
            if rng.below(10) < 7 {
                let server = format!("srv{}", rng.below(4));
                let tool = format!("mcp__{server}__do");
                BatchCallDescriptor {
                    index,
                    tool_name: tool,
                    mutability: ToolMutability::GlobalSideEffect,
                    target_path: None,
                    is_file_read: false,
                    plugin: Some(server),
                    loop_blocked,
                }
            } else {
                BatchCallDescriptor {
                    index,
                    tool_name: "terminal".to_string(),
                    mutability: ToolMutability::GlobalSideEffect,
                    target_path: None,
                    is_file_read: false,
                    plugin: None,
                    loop_blocked,
                }
            }
        }
        _ => unreachable!(),
    }
}

fn flatten(waves: &[ToolBatchWave]) -> Vec<usize> {
    let mut out = Vec::new();
    for wave in waves {
        match wave {
            ToolBatchWave::Parallel(v) | ToolBatchWave::PluginLane(v) => {
                out.extend(v.iter().copied())
            }
            ToolBatchWave::Serial(i) => out.push(*i),
        }
    }
    out
}

struct WaveMap {
    flat: Vec<usize>,
    wave_of: Vec<usize>,
}

fn build_wave_map(waves: &[ToolBatchWave], n: usize) -> WaveMap {
    let flat = flatten(waves);
    let mut wave_of = vec![usize::MAX; n];
    for (wi, wave) in waves.iter().enumerate() {
        let indices: Vec<usize> = match wave {
            ToolBatchWave::Parallel(v) | ToolBatchWave::PluginLane(v) => v.clone(),
            ToolBatchWave::Serial(i) => vec![*i],
        };
        for idx in indices {
            assert!(idx < n, "wave index {idx} out of range for batch size {n}");
            assert_eq!(wave_of[idx], usize::MAX, "index {idx} planned twice");
            wave_of[idx] = wi;
        }
    }
    WaveMap { flat, wave_of }
}

#[test]
fn plan_waves_permutation_isolation_ordering_and_hazards() {
    let mut rng = Rng::new(0x51DC_0000_0001);

    for batch in 0..1000u64 {
        let n = 1 + rng.below(20) as usize;
        let descs: Vec<BatchCallDescriptor> =
            (0..n).map(|i| random_descriptor(&mut rng, i)).collect();
        let waves = plan_tool_batch_waves(&descs);
        let map = build_wave_map(&waves, n);

        // 1. Exact permutation invariant: flattening all waves yields every
        // index 0..N exactly once and preserves emitted order.
        let expected: Vec<usize> = (0..n).collect();
        assert_eq!(
            map.flat, expected,
            "batch {batch}: not an exact permutation"
        );
        assert!(map.wave_of.iter().all(|&w| w != usize::MAX));

        // 2. Serial isolation, and no write/global side effect shares a
        // concurrent wave with another call (except distinct-server MCP calls
        // in a PluginLane).
        for (wi, wave) in waves.iter().enumerate() {
            match wave {
                ToolBatchWave::Serial(i) => {
                    let d = &descs[*i];
                    assert!(
                        !d.loop_blocked && d.mutability != ToolMutability::ReadOnly,
                        "batch {batch}: read/blocked call {i} in Serial wave {wi}"
                    );
                    assert!(
                        matches!(
                            d.mutability,
                            ToolMutability::FileWrite | ToolMutability::GlobalSideEffect
                        ),
                        "batch {batch}: unexpected Serial mutability"
                    );
                }
                ToolBatchWave::Parallel(indices) => {
                    for &i in indices {
                        let d = &descs[i];
                        assert!(
                            d.loop_blocked || d.mutability == ToolMutability::ReadOnly,
                            "batch {batch}: side-effecting call {i} in Parallel wave {wi}"
                        );
                    }
                }
                ToolBatchWave::PluginLane(indices) => {
                    let mut servers: Vec<&str> = Vec::new();
                    for &i in indices {
                        let d = &descs[i];
                        assert!(
                            !d.loop_blocked && d.mutability == ToolMutability::GlobalSideEffect,
                            "batch {batch}: non-MCP mutating call {i} in PluginLane {wi}"
                        );
                        let plugin = d
                            .plugin
                            .as_deref()
                            .expect("PluginLane call must have a plugin server");
                        assert!(
                            !servers.contains(&plugin),
                            "batch {batch}: same server {plugin} twice in PluginLane {wi}"
                        );
                        servers.push(plugin);
                    }
                }
            }
        }

        // Every non-read-only FileWrite or GlobalSideEffect call without an
        // MCP plugin must be alone in a Serial wave.
        for d in &descs {
            if !d.loop_blocked
                && matches!(
                    d.mutability,
                    ToolMutability::FileWrite | ToolMutability::GlobalSideEffect
                )
            {
                let wi = map.wave_of[d.index];
                match &waves[wi] {
                    ToolBatchWave::Serial(i) => assert_eq!(*i, d.index),
                    ToolBatchWave::PluginLane(indices) => {
                        assert!(
                            d.mutability == ToolMutability::GlobalSideEffect && d.plugin.is_some(),
                            "batch {batch}: non-MCP side effect {} in PluginLane",
                            d.index
                        );
                        assert!(!indices.is_empty());
                    }
                    ToolBatchWave::Parallel(_) => {
                        panic!("batch {batch}: side effect {} in Parallel wave", d.index)
                    }
                }
            }
        }

        // 3. Same-server MCP ordering invariant: calls to the same plugin never
        // share a PluginLane and their relative order is preserved.
        let mut plugin_orders: Vec<(String, Vec<usize>)> = Vec::new();
        for (wi, wave) in waves.iter().enumerate() {
            if let ToolBatchWave::PluginLane(indices) = wave {
                for &i in indices {
                    let d = &descs[i];
                    if let Some(plugin) = &d.plugin {
                        match plugin_orders.iter_mut().find(|(p, _)| p == plugin) {
                            Some((_, order)) => {
                                assert!(
                                    order.last().copied().unwrap_or(0) < i,
                                    "batch {batch}: server {plugin} order violated at wave {wi}"
                                );
                                assert!(
                                    !order.iter().any(|&prev| map.wave_of[prev] == wi),
                                    "batch {batch}: server {plugin} shares lane {wi}"
                                );
                                order.push(i);
                            }
                            None => plugin_orders.push((plugin.clone(), vec![i])),
                        }
                    }
                }
            }
        }

        // 4. Read/write path hazard invariant: a file read and a file write
        // targeting overlapping paths never share a wave and keep index order.
        for read in &descs {
            if !read.is_file_read {
                continue;
            }
            let Some(read_path) = read.target_path.as_deref() else {
                continue;
            };
            for write in &descs {
                if write.mutability != ToolMutability::FileWrite {
                    continue;
                }
                let Some(write_path) = write.target_path.as_deref() else {
                    continue;
                };
                if !paths_overlap(read_path, write_path) {
                    continue;
                }
                let rw = map.wave_of[read.index];
                let ww = map.wave_of[write.index];
                assert_ne!(
                    rw, ww,
                    "batch {batch}: read {} and write {} overlap in same wave {rw}",
                    read.index, write.index
                );
                if read.index < write.index {
                    assert!(
                        rw < ww,
                        "batch {batch}: read {} after write {} despite earlier index",
                        read.index,
                        write.index
                    );
                } else {
                    assert!(
                        ww < rw,
                        "batch {batch}: write {} after read {} despite earlier index",
                        write.index,
                        read.index
                    );
                }
            }
        }
    }
}

#[cfg(kani)]
mod kani_proofs {
    use super::*;

    fn descriptor(
        index: usize,
        mutability: ToolMutability,
        plugin: Option<String>,
        loop_blocked: bool,
    ) -> BatchCallDescriptor {
        BatchCallDescriptor {
            index,
            tool_name: String::new(),
            mutability,
            target_path: None,
            is_file_read: mutability == ToolMutability::ReadOnly,
            plugin,
            loop_blocked,
        }
    }

    fn parallel_has(wave: &ToolBatchWave, a: usize, b: usize) -> bool {
        match wave {
            ToolBatchWave::Parallel(v) => v.len() == 2 && v[0] == a && v[1] == b,
            _ => false,
        }
    }

    fn parallel_one(wave: &ToolBatchWave, a: usize) -> bool {
        match wave {
            ToolBatchWave::Parallel(v) => v.len() == 1 && v[0] == a,
            _ => false,
        }
    }

    fn serial_is(wave: &ToolBatchWave, a: usize) -> bool {
        matches!(wave, ToolBatchWave::Serial(i) if *i == a)
    }

    fn lane_one(wave: &ToolBatchWave, a: usize) -> bool {
        match wave {
            ToolBatchWave::PluginLane(v) => v.len() == 1 && v[0] == a,
            _ => false,
        }
    }

    fn lane_pair(wave: &ToolBatchWave, a: usize, b: usize) -> bool {
        match wave {
            ToolBatchWave::PluginLane(v) => v.len() == 2 && v[0] == a && v[1] == b,
            _ => false,
        }
    }

    /// Bounded Kani proofs of the wave planner's permutation, serial-isolation,
    /// and per-server-lane ordering across representative descriptor mixes.
    #[kani::proof]
    #[kani::unwind(3)]
    fn plan_read_only_pair_stays_parallel() {
        let waves = plan_tool_batch_waves(&[
            descriptor(0, ToolMutability::ReadOnly, None, false),
            descriptor(1, ToolMutability::ReadOnly, None, false),
        ]);
        kani::assert(waves.len() == 1, "read pair is one wave");
        kani::assert(
            parallel_has(&waves[0], 0, 1),
            "read pair stays parallel in index order",
        );
    }

    #[kani::proof]
    #[kani::unwind(3)]
    fn plan_read_then_write_serializes_write() {
        let waves = plan_tool_batch_waves(&[
            descriptor(0, ToolMutability::ReadOnly, None, false),
            descriptor(1, ToolMutability::FileWrite, None, false),
        ]);
        kani::assert(waves.len() == 2, "read/write is two waves");
        kani::assert(parallel_one(&waves[0], 0), "leading read is parallel");
        kani::assert(serial_is(&waves[1], 1), "following write is serial");
    }

    #[kani::proof]
    #[kani::unwind(3)]
    fn plan_write_then_read_serializes_write() {
        let waves = plan_tool_batch_waves(&[
            descriptor(0, ToolMutability::FileWrite, None, false),
            descriptor(1, ToolMutability::ReadOnly, None, false),
        ]);
        kani::assert(waves.len() == 2, "write/read is two waves");
        kani::assert(serial_is(&waves[0], 0), "leading write is serial");
        kani::assert(parallel_one(&waves[1], 1), "following read is parallel");
    }

    #[kani::proof]
    #[kani::unwind(3)]
    fn plan_write_pair_serializes_both() {
        let waves = plan_tool_batch_waves(&[
            descriptor(0, ToolMutability::FileWrite, None, false),
            descriptor(1, ToolMutability::FileWrite, None, false),
        ]);
        kani::assert(waves.len() == 2, "write/write is two waves");
        kani::assert(serial_is(&waves[0], 0), "first write is serial");
        kani::assert(serial_is(&waves[1], 1), "second write is serial");
    }

    #[kani::proof]
    #[kani::unwind(3)]
    fn plan_loop_blocked_read_is_parallel_eligible() {
        let waves = plan_tool_batch_waves(&[
            descriptor(0, ToolMutability::ReadOnly, None, true),
            descriptor(1, ToolMutability::ReadOnly, None, false),
        ]);
        kani::assert(waves.len() == 1, "blocked read pair is one wave");
        kani::assert(parallel_has(&waves[0], 0, 1), "blocked read stays parallel");
    }

    #[kani::proof]
    #[kani::unwind(3)]
    fn plan_global_then_read_isolated() {
        let waves = plan_tool_batch_waves(&[
            descriptor(0, ToolMutability::GlobalSideEffect, None, false),
            descriptor(1, ToolMutability::ReadOnly, None, false),
        ]);
        kani::assert(waves.len() == 2, "global/read is two waves");
        kani::assert(serial_is(&waves[0], 0), "global side effect is serial");
        kani::assert(parallel_one(&waves[1], 1), "following read is parallel");
    }

    #[kani::proof]
    #[kani::unwind(3)]
    fn plan_mcp_same_server_lanes_separate() {
        let waves = plan_tool_batch_waves(&[
            descriptor(
                0,
                ToolMutability::GlobalSideEffect,
                Some(String::from("a")),
                false,
            ),
            descriptor(
                1,
                ToolMutability::GlobalSideEffect,
                Some(String::from("a")),
                false,
            ),
        ]);
        kani::assert(waves.len() == 2, "same server is two lanes");
        kani::assert(lane_one(&waves[0], 0), "first same-server call alone");
        kani::assert(lane_one(&waves[1], 1), "second same-server call alone");
    }

    #[kani::proof]
    #[kani::unwind(3)]
    fn plan_mcp_distinct_servers_share_lane() {
        let waves = plan_tool_batch_waves(&[
            descriptor(
                0,
                ToolMutability::GlobalSideEffect,
                Some(String::from("a")),
                false,
            ),
            descriptor(
                1,
                ToolMutability::GlobalSideEffect,
                Some(String::from("b")),
                false,
            ),
        ]);
        kani::assert(waves.len() == 1, "distinct servers share one lane");
        kani::assert(lane_pair(&waves[0], 0, 1), "lane keeps emitted order");
    }
}
