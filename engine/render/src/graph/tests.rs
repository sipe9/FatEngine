//! Render graph compilation: unit tests and randomized invariants (no GPU).

use std::collections::HashMap;

use fe_rhi::{
    BufferAccess, BufferView, Format, HeapCategory, Requirements, TextureLayout, TextureUsage,
};

use super::*;

/// Sizes like a GPU would report them: 64 KiB granularity.
struct Oracle;

impl PlacementOracle for Oracle {
    fn requirements(&self, desc: &ResourceDesc) -> Requirements {
        match *desc {
            ResourceDesc::Texture {
                width,
                height,
                usage,
                ..
            } => Requirements {
                size: (u64::from(width) * u64::from(height) * 4).next_multiple_of(65_536),
                alignment: 65_536,
                category: if usage.render_target {
                    HeapCategory::RenderTarget
                } else {
                    HeapCategory::Texture
                },
            },
            ResourceDesc::Buffer { size } => Requirements {
                size: size.next_multiple_of(65_536),
                alignment: 65_536,
                category: HeapCategory::Buffer,
            },
        }
    }
}

const ALL: TextureUsage = TextureUsage {
    sampled: true,
    storage: true,
    render_target: true,
    depth_stencil: false,
};
const SAMPLED_STORAGE: TextureUsage = TextureUsage {
    sampled: true,
    storage: true,
    render_target: false,
    depth_stencil: false,
};
const DEPTH: TextureUsage = TextureUsage {
    sampled: false,
    storage: false,
    render_target: false,
    depth_stencil: true,
};
const RAW: BufferView = BufferView::Raw;

fn tex(layout: TextureLayout) -> State {
    State::Texture(layout)
}

fn buf(access: BufferAccess) -> State {
    State::Buffer(access)
}

fn output(graph: &mut RenderGraph<'_>) -> ResourceId {
    graph.import_desc(
        "output",
        ResourceDesc::Texture {
            width: 64,
            height: 64,
            format: Format::Bgra8Unorm,
            usage: ALL,
        },
        tex(TextureLayout::Undefined),
        tex(TextureLayout::CopySource),
    )
}

#[test]
fn chain_gets_exact_barriers_and_final_state() {
    let mut g = RenderGraph::new();
    let a = g.create_texture("a", 64, 64, Format::Rgba16Float, SAMPLED_STORAGE);
    let out = output(&mut g);
    g.add_pass("write").texture(a, TextureUse::Storage).finish();
    g.add_pass("compose")
        .texture(a, TextureUse::Sampled)
        .texture(out, TextureUse::RenderTarget)
        .finish();
    let c = g.compile(&Oracle).unwrap();
    assert_eq!(c.culled, Vec::<String>::new());
    assert_eq!(
        c.passes[0].barriers,
        vec![Barrier {
            resource: a,
            before: tex(TextureLayout::Undefined),
            after: tex(TextureLayout::UnorderedAccess),
            aliasing: true,
        }]
    );
    assert_eq!(
        c.passes[1].barriers,
        vec![
            Barrier {
                resource: a,
                before: tex(TextureLayout::UnorderedAccess),
                after: tex(TextureLayout::ShaderResource),
                aliasing: false,
            },
            Barrier {
                resource: out,
                before: tex(TextureLayout::Undefined),
                after: tex(TextureLayout::RenderTarget),
                aliasing: false,
            },
        ]
    );
    assert_eq!(
        c.final_barriers,
        vec![Barrier {
            resource: out,
            before: tex(TextureLayout::RenderTarget),
            after: tex(TextureLayout::CopySource),
            aliasing: false,
        }]
    );
    assert_eq!(c.resources[a.index()].first, Some(0));
    assert_eq!(c.resources[a.index()].last, Some(1));
    assert!(
        c.resources[out.index()].placement.is_none(),
        "imported memory is not the graph's"
    );
}

#[test]
fn passes_that_feed_no_output_are_culled() {
    let mut g = RenderGraph::new();
    let unused = g.create_buffer("unused", 1024);
    let used = g.create_buffer("used", 1024);
    let out = output(&mut g);
    g.add_pass("dead")
        .buffer(unused, BufferUse::Storage(RAW))
        .finish();
    g.add_pass("dead-reader")
        .buffer(unused, BufferUse::ShaderRead(RAW))
        .finish();
    g.add_pass("producer")
        .buffer(used, BufferUse::Storage(RAW))
        .finish();
    g.add_pass("consumer")
        .buffer(used, BufferUse::ShaderRead(RAW))
        .texture(out, TextureUse::RenderTarget)
        .finish();
    g.add_pass("readback").side_effect().finish();
    let c = g.compile(&Oracle).unwrap();
    let names: Vec<&str> = c.passes.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(names, ["producer", "consumer", "readback"]);
    assert_eq!(c.culled, ["dead", "dead-reader"]);
    assert!(
        c.resources[unused.index()].placement.is_none(),
        "culled transients get no memory"
    );
}

#[test]
fn reading_an_unwritten_transient_is_an_error() {
    let mut g = RenderGraph::new();
    let a = g.create_buffer("a", 256);
    g.add_pass("reader")
        .buffer(a, BufferUse::ShaderRead(RAW))
        .side_effect()
        .finish();
    assert_eq!(
        g.compile(&Oracle),
        Err(GraphError::ReadBeforeWrite {
            pass: "reader".into(),
            resource: "a".into()
        })
    );
}

#[test]
fn invalid_uses_are_errors() {
    let mut g = RenderGraph::new();
    let t = g.create_texture("t", 8, 8, Format::Rgba8Unorm, SAMPLED_STORAGE);
    g.add_pass("p")
        .texture(t, TextureUse::Storage)
        .texture(t, TextureUse::Sampled)
        .side_effect()
        .finish();
    assert!(matches!(
        g.compile(&Oracle),
        Err(GraphError::ConflictingUse { .. })
    ));

    let mut g = RenderGraph::new();
    let b = g.create_buffer("b", 64);
    g.add_pass("p")
        .texture(b, TextureUse::Storage)
        .side_effect()
        .finish();
    assert!(matches!(
        g.compile(&Oracle),
        Err(GraphError::WrongKind { .. })
    ));

    let mut g = RenderGraph::new();
    let t = g.create_texture("t", 8, 8, Format::Rgba8Unorm, SAMPLED_STORAGE);
    g.add_pass("p")
        .texture(t, TextureUse::RenderTarget)
        .side_effect()
        .finish();
    assert!(matches!(
        g.compile(&Oracle),
        Err(GraphError::UsageNotAllowed { .. })
    ));

    // The same use twice is fine.
    let mut g = RenderGraph::new();
    let t = g.create_texture("t", 8, 8, Format::Rgba8Unorm, SAMPLED_STORAGE);
    g.add_pass("p")
        .texture(t, TextureUse::Storage)
        .texture(t, TextureUse::Storage)
        .side_effect()
        .finish();
    assert_eq!(g.compile(&Oracle).unwrap().passes[0].uses.len(), 1);
}

#[test]
fn dependent_storage_writes_get_uav_barriers() {
    let mut g = RenderGraph::new();
    let b = g.create_buffer("b", 4096);
    g.add_pass("first")
        .buffer(b, BufferUse::Storage(RAW))
        .finish();
    g.add_pass("second")
        .buffer(b, BufferUse::Storage(RAW))
        .side_effect()
        .finish();
    let c = g.compile(&Oracle).unwrap();
    assert_eq!(
        c.passes[1].barriers,
        vec![Barrier {
            resource: b,
            before: buf(BufferAccess::UnorderedAccess),
            after: buf(BufferAccess::UnorderedAccess),
            aliasing: false,
        }]
    );

    // Two reads in the same state need nothing.
    let mut g = RenderGraph::new();
    let b = g.create_buffer("b", 4096);
    g.add_pass("w").buffer(b, BufferUse::Storage(RAW)).finish();
    g.add_pass("r1")
        .buffer(b, BufferUse::ShaderRead(RAW))
        .side_effect()
        .finish();
    g.add_pass("r2")
        .buffer(b, BufferUse::ShaderRead(RAW))
        .side_effect()
        .finish();
    let c = g.compile(&Oracle).unwrap();
    assert!(
        c.passes[2].barriers.is_empty(),
        "{:?}",
        c.passes[2].barriers
    );
}

#[test]
fn disjoint_lifetimes_share_memory() {
    let mut g = RenderGraph::new();
    let out = output(&mut g);
    // a: passes 0–1, b: 2–3, c: 1–2 (overlaps both).
    let a = g.create_buffer("a", 100_000);
    let b = g.create_buffer("b", 300_000);
    let c_ = g.create_buffer("c", 50_000);
    g.add_pass("p0").buffer(a, BufferUse::Storage(RAW)).finish();
    g.add_pass("p1")
        .buffer(a, BufferUse::ShaderRead(RAW))
        .buffer(c_, BufferUse::Storage(RAW))
        .finish();
    g.add_pass("p2")
        .buffer(c_, BufferUse::ShaderRead(RAW))
        .buffer(b, BufferUse::Storage(RAW))
        .finish();
    g.add_pass("p3")
        .buffer(b, BufferUse::ShaderRead(RAW))
        .texture(out, TextureUse::RenderTarget)
        .finish();
    let c = g.compile(&Oracle).unwrap();
    let slot = |id: ResourceId| c.resources[id.index()].placement.unwrap().slot;
    assert_eq!(slot(a), slot(b), "a and b never live at the same time");
    assert_ne!(slot(a), slot(c_));
    assert_eq!(c.slots.len(), 2);
    assert_eq!(
        c.slots[slot(a)].size,
        327_680,
        "grown to the larger occupant"
    );
    assert_eq!(c.slots[slot(a)].occupants, vec![a, b]);
    assert!(c.transient_bytes() < c.unaliased_bytes());
    // b's first use waits for a's last (aliasing barrier).
    assert!(
        c.passes[2]
            .barriers
            .iter()
            .any(|x| x.resource == b && x.aliasing)
    );
}

#[test]
fn depth_buffers_get_depth_layouts_and_need_depth_usage() {
    let mut g = RenderGraph::new();
    let out = output(&mut g);
    let depth = g.create_texture("depth", 64, 64, Format::D32Float, DEPTH);
    g.add_pass("draw")
        .texture(out, TextureUse::RenderTarget)
        .texture(depth, TextureUse::DepthWrite)
        .finish();
    let c = g.compile(&Oracle).unwrap();
    assert!(c.passes[0].barriers.contains(&Barrier {
        resource: depth,
        before: tex(TextureLayout::Undefined),
        after: tex(TextureLayout::DepthWrite),
        aliasing: true,
    }));

    let mut g = RenderGraph::new();
    let not_depth = g.create_texture("color", 64, 64, Format::Rgba8Unorm, ALL);
    g.add_pass("draw")
        .texture(not_depth, TextureUse::DepthWrite)
        .side_effect()
        .finish();
    assert!(matches!(
        g.compile(&Oracle),
        Err(GraphError::UsageNotAllowed { .. })
    ));
}

#[test]
fn heap_categories_never_share_slots() {
    let mut g = RenderGraph::new();
    let out = output(&mut g);
    let rt = g.create_texture("rt", 64, 64, Format::Rgba8Unorm, ALL);
    let tx = g.create_texture("tx", 64, 64, Format::Rgba8Unorm, SAMPLED_STORAGE);
    let bf = g.create_buffer("bf", 4096);
    g.add_pass("rt")
        .texture(rt, TextureUse::RenderTarget)
        .finish();
    g.add_pass("rt-read")
        .texture(rt, TextureUse::Sampled)
        .texture(tx, TextureUse::Storage)
        .finish();
    g.add_pass("tx-read")
        .texture(tx, TextureUse::Sampled)
        .buffer(bf, BufferUse::Storage(RAW))
        .finish();
    g.add_pass("bf-read")
        .buffer(bf, BufferUse::ShaderRead(RAW))
        .texture(out, TextureUse::RenderTarget)
        .finish();
    let c = g.compile(&Oracle).unwrap();
    assert_eq!(c.slots.len(), 3);
    let categories: Vec<HeapCategory> = c.slots.iter().map(|s| s.category).collect();
    assert_eq!(
        categories,
        [
            HeapCategory::RenderTarget,
            HeapCategory::Texture,
            HeapCategory::Buffer
        ]
    );
}

#[test]
fn manifest_describes_the_frame() {
    let mut g = RenderGraph::new();
    let a = g.create_texture("scene color", 64, 64, Format::Rgba16Float, SAMPLED_STORAGE);
    let out = output(&mut g);
    g.add_pass("draw").texture(a, TextureUse::Storage).finish();
    g.add_pass("tonemap")
        .texture(a, TextureUse::Sampled)
        .texture(out, TextureUse::RenderTarget)
        .finish();
    g.add_pass("unused")
        .texture(a, TextureUse::Storage)
        .finish();
    let m = g.compile(&Oracle).unwrap().manifest();
    assert_eq!(m["passes"][1]["name"], "tonemap");
    assert_eq!(m["passes"][1]["uses"][0]["use"], "Sampled");
    assert_eq!(
        m["passes"][1]["barriers"][0]["after"],
        "texture:ShaderResource"
    );
    assert_eq!(m["culled"][0], "unused");
    assert_eq!(m["resources"][0]["name"], "scene color");
    assert_eq!(m["resources"][0]["desc"]["format"], "rgba16-float");
    assert_eq!(m["resources"][0]["first_pass"], "draw");
    assert_eq!(m["resources"][0]["last_pass"], "tonemap");
    assert_eq!(m["resources"][1]["imported"], true);
    assert_eq!(m["final_barriers"][0]["after"], "texture:CopySource");
    assert!(m["memory"]["transient_bytes"].as_u64().unwrap() > 0);
}

/// xorshift64*: deterministic randomness without a dependency.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

const TEXTURE_USES: [TextureUse; 5] = [
    TextureUse::RenderTarget,
    TextureUse::Sampled,
    TextureUse::Storage,
    TextureUse::CopySource,
    TextureUse::CopyDest,
];
const BUFFER_USES: [BufferUse; 6] = [
    BufferUse::ShaderRead(RAW),
    BufferUse::Storage(BufferView::Structured { stride: 16 }),
    BufferUse::CopySource,
    BufferUse::CopyDest,
    BufferUse::Indirect,
    BufferUse::Index,
];

/// A random valid graph: transients are written before they are read.
fn random_graph(seed: u64) -> RenderGraph<'static> {
    let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let mut g = RenderGraph::new();
    let mut resources = Vec::new();
    for i in 0..1 + rng.below(10) {
        let imported = rng.below(4) == 0;
        let texture = rng.below(2) == 0;
        let desc = if texture {
            ResourceDesc::Texture {
                width: 16 << rng.below(5),
                height: 16 << rng.below(5),
                format: Format::Rgba8Unorm,
                usage: ALL,
            }
        } else {
            ResourceDesc::Buffer {
                size: 1 + rng.below(1 << 20) as u64,
            }
        };
        let id = if imported {
            let (initial, final_state) = if texture {
                (
                    tex(TextureLayout::Undefined),
                    tex([
                        TextureLayout::Present,
                        TextureLayout::CopySource,
                        TextureLayout::ShaderResource,
                    ][rng.below(3)]),
                )
            } else {
                (buf(BufferAccess::None), buf(BufferAccess::ShaderRead))
            };
            g.import_desc(&format!("import{i}"), desc, initial, final_state)
        } else {
            g.add_resource(&format!("t{i}"), desc, None)
        };
        resources.push(id);
    }
    let mut written = vec![false; resources.len()];
    for p in 0..1 + rng.below(12) {
        let mut pass = g.add_pass(&format!("pass{p}"));
        for _ in 0..rng.below(4) {
            let r = rng.below(resources.len());
            let id = resources[r];
            let is_texture = pass.graph.resources[id.index()].desc.is_texture();
            let imported = pass.graph.resources[id.index()].imported.is_some();
            let mut use_ = if is_texture {
                Use::Texture(TEXTURE_USES[rng.below(5)])
            } else {
                Use::Buffer(BUFFER_USES[rng.below(BUFFER_USES.len())])
            };
            if !imported && !written[r] && !use_.writes() {
                use_ = if is_texture {
                    Use::Texture(TextureUse::CopyDest)
                } else {
                    Use::Buffer(BufferUse::CopyDest)
                };
            }
            // One use per resource per pass.
            if pass.graph.passes[pass.index]
                .uses
                .iter()
                .any(|(x, _)| *x == id)
            {
                continue;
            }
            written[r] |= use_.writes();
            pass = pass.add(id, use_);
        }
        if rng.below(5) == 0 {
            pass = pass.side_effect();
        }
        pass.finish();
    }
    g
}

/// Replays the compiled barriers and checks every pass sees its resources in the state it
/// declared, and that imported resources end in their final state.
fn check_states(g: &RenderGraph<'_>, c: &CompiledGraph) {
    let mut state: Vec<Option<State>> = g
        .resources
        .iter()
        .map(|r| r.imported.map(|(initial, _)| initial))
        .collect();
    let mut aliased = vec![0; g.resources.len()];
    for pass in &c.passes {
        for b in &pass.barriers {
            let current = &mut state[b.resource.index()];
            if b.aliasing {
                assert!(
                    current.is_none(),
                    "aliasing barrier only on a transient's first use"
                );
                assert!(g.resources[b.resource.index()].imported.is_none());
                aliased[b.resource.index()] += 1;
            } else {
                assert_eq!(*current, Some(b.before), "barrier from the actual state");
            }
            *current = Some(b.after);
        }
        for (id, use_) in &pass.uses {
            assert_eq!(
                state[id.index()],
                Some(use_.state()),
                "pass {} sees {id:?}",
                pass.name
            );
        }
    }
    for b in &c.final_barriers {
        assert_eq!(state[b.resource.index()], Some(b.before));
        state[b.resource.index()] = Some(b.after);
    }
    for (i, r) in g.resources.iter().enumerate() {
        if let Some((_, final_state)) = r.imported
            && state[i].is_some()
        {
            assert_eq!(
                state[i],
                Some(final_state),
                "{} ends in its final state",
                r.name
            );
        }
        if r.imported.is_none() {
            let used = c.resources[i].first.is_some();
            assert_eq!(
                aliased[i],
                usize::from(used),
                "{}: one aliasing barrier per used transient",
                r.name
            );
        }
    }
}

fn check_memory(c: &CompiledGraph) {
    let mut per_slot: HashMap<usize, Vec<(usize, usize)>> = HashMap::new();
    for (i, r) in c.resources.iter().enumerate() {
        match (r.imported, r.first, r.placement) {
            (true, _, placement) => assert!(placement.is_none()),
            (false, None, placement) => {
                assert!(placement.is_none(), "unused transients get no memory")
            }
            (false, Some(first), Some(p)) => {
                let slot = &c.slots[p.slot];
                assert_eq!(slot.category, p.requirements.category);
                assert!(slot.size >= p.requirements.size);
                assert!(slot.occupants.contains(&ResourceId(i as u32)));
                per_slot
                    .entry(p.slot)
                    .or_default()
                    .push((first, r.last.unwrap()));
            }
            (false, Some(_), None) => panic!("used transient {} has no memory", r.name),
        }
    }
    for (slot, mut lifetimes) in per_slot {
        lifetimes.sort_unstable();
        for pair in lifetimes.windows(2) {
            assert!(
                pair[0].1 < pair[1].0,
                "slot {slot}: lifetimes {pair:?} overlap"
            );
        }
    }
    assert!(c.transient_bytes() <= c.unaliased_bytes());
}

fn check_culling(g: &RenderGraph<'_>, c: &CompiledGraph) {
    let surviving: Vec<usize> = c.passes.iter().map(|p| p.index).collect();
    for (i, pass) in g.passes.iter().enumerate() {
        if surviving.contains(&i) {
            continue;
        }
        assert!(!pass.side_effect);
        for (id, use_) in &pass.uses {
            if !use_.writes() {
                continue;
            }
            assert!(
                g.resources[id.index()].imported.is_none(),
                "culled {} writes an output",
                pass.name
            );
            let used_later = c
                .passes
                .iter()
                .filter(|p| p.index > i)
                .any(|p| p.uses.iter().any(|(r, _)| r == id));
            assert!(!used_later, "culled {} feeds a surviving pass", pass.name);
        }
    }
}

#[test]
fn random_graphs_compile_to_valid_schedules() {
    let (mut shared_slots, mut culled, mut uav_barriers) = (0, 0, 0);
    for seed in 0..2_000 {
        let g = random_graph(seed);
        let c = g
            .compile(&Oracle)
            .unwrap_or_else(|e| panic!("seed {seed}: {e}\n{g:#?}"));
        check_states(&g, &c);
        check_memory(&c);
        check_culling(&g, &c);
        assert_eq!(g.compile(&Oracle).unwrap(), c, "seed {seed}: deterministic");
        shared_slots += c.slots.iter().filter(|s| s.occupants.len() > 1).count();
        culled += c.culled.len();
        uav_barriers += c
            .passes
            .iter()
            .flat_map(|p| &p.barriers)
            .filter(|b| b.before == b.after)
            .count();
    }
    // The generator exercises what the invariants are about.
    assert!(
        shared_slots > 200 && culled > 200 && uav_barriers > 50,
        "{shared_slots} {culled} {uav_barriers}"
    );
}
