// The world radiance cache (GI v2 step 1, docs/research/gi-v2-design.md; fe_render::radiance_cache):
// a sparse spatial hash table of irradiance, allocated where lookups and rays ask, with no range
// limit.
//
// - An entry is a cell of world space at a level of detail, facing one of six axis directions,
//   and stores the irradiance arriving at a surface there facing that way. Lookups blend the
//   axes by the squared normal components (an ambient cube), so light turns smoothly with the
//   normal, and a wall's two faces never share an entry.
// - Levels by distance from the camera: a point at distance d sits between levels floor(x) and
//   floor(x) + 1, x = log2(max(d, d0) / d0), cell size s0 · 2^level. Lookups read both and blend
//   them by frac(x): no edge anywhere, and a point's light changes smoothly as the camera moves.
// - The table: open addressing with linear probing over a power-of-two slot count. A slot holds
//   a 32-bit fingerprint of its key (a different hash than the slot's), so inserts need only
//   32-bit compare-exchange; 0 is empty, 1 a tombstone (a swept entry, reused by inserts).
// - Entries update themselves (`cache_update`): their own rays from a surface point in their
//   cell, hit-shaded with the cache at the hits (a bounce a frame).
// - Deterministic: the same frames give the same table and light, run after run. Every lookup
//   that allocates claims a new entry with its surface point (64-bit atomic max over a packed
//   claim, `frame.gi_cache.w`), and `cache_maintain` places the entry from the winning claim
//   next frame (the surface point nearest the cell's centre), so which thread won the slot
//   decides nothing; an insert that loses its slot to another key looks again; hashes of the key,
//   not the slot, seed the rays; updates are committed after the update pass, not read while
//   written. Lookups count an entry not yet placed as missing.
//
// Needs `frame` (SceneFrame: gi_cache*). Lookups that allocate (`cache_inserts`) are for the
// passes that hold the table as UAVs: the gather, the cache's own passes.

static const uint GI_CACHE = 16;
static const uint CACHE_EMPTY = 0;
static const uint CACHE_TOMBSTONE = 1;
// Slots a lookup or insert probes before it gives up (the caller falls back to a coarser level).
static const uint CACHE_PROBES = 8;
static const uint CACHE_MAX_LEVEL = 15;
// Updates an entry needs before lookups trust it fully (each traces CACHE_RAYS rays, Scene.hlsl).
static const float CACHE_TRUSTED_UPDATES = 4.0;

// Entries allocated by update rays (`flags`): secondary. What their own update rays read stays
// in the table only while something else uses it (a secondary entry marks nothing used). Set at
// placement when no primary lookup claimed or read the entry (CACHE_PRIMARY_SEEN) before it.
static const uint CACHE_SECONDARY = 8;
// `flags`: placed (its position and normal set from the winning claim, `cache_maintain`); a
// primary lookup saw it before then; its level (bits 8 to 11). The axis is bits 0 to 2.
static const uint CACHE_PLACED = 16;
static const uint CACHE_PRIMARY_SEEN = 32;
static const uint CACHE_LEVEL_SHIFT = 8;
// A placed entry's lease (`cache_maintain`): once every CACHE_LEASE frames (at a phase from its
// key) it is open for a frame. Primary lookups whose surface point lies at its own (on its plane,
// within CACHE_CONFIRM_DISTANCE cells) confirm it; others claim it as before placement. Unconfirmed
// with a claim, it moves to the best claim (its history reset when that is another surface). A
// cell across the foot of a wall holds floor on both sides on one plane, and the first claims
// decide where it sits: placed from outside (the editor starts out there), the room's lookups
// would read the outside's light through the wall for good. The view's rays now move it to the
// side they see; where they see both (an open doorway) the placement is confirmed and stays.
static const uint CACHE_OPEN = 64;
static const uint CACHE_CONFIRMED = 128;
static const uint CACHE_LEASE = 8;
static const float CACHE_CONFIRM_DISTANCE = 0.25;

// Lookups in this pass allocate missing entries with these flags (CACHE_SECONDARY from update
// rays) and, with `cache_marks`, mark the ones they read as used. A primary lookup promotes a
// secondary entry it finds.
static bool cache_inserts = false;
static bool cache_marks = true;
static uint cache_insert_flags = 0;
// Lookups at surfaces the view shows (the gather's pixels, the screen probes' own points): their
// claims win over others', then the nearest to the cell's centre. A cell across the foot of a
// wall holds floor on both sides on one plane; the view's side is the one to keep.
static bool cache_claim_view = false;
// A lease's confirmations (CACHE_OPEN) check with a ray that nothing lies between the lookup's
// point and the entry's (a door a few centimetres thick: its jambs run through on one plane).
// Only the passes with the scene's acceleration structure at hand turn it on.
static bool cache_confirm_ray = false;
// Lookups take one sample (`cache_light_sampled`, for ray ends), its random sequence's state.
static bool cache_sampled = false;
static uint cache_seed = 0;

bool cache_on()
{
    return (frame.gi.w & GI_CACHE) != 0;
}

RWStructuredBuffer<uint> cache_keys()
{
    return ResourceDescriptorHeap[frame.gi_cache.x];
}

RWStructuredBuffer<GpuCacheEntry> cache_entries()
{
    return ResourceDescriptorHeap[frame.gi_cache.y];
}

// The slots' claims (0: none; else the bitwise not of the best claim's packing, so the atomic max
// keeps the least packing).
RWStructuredBuffer<uint64_t> cache_claims()
{
    return ResourceDescriptorHeap[frame.gi_cache.w];
}

uint cache_frame()
{
    return frame.gi_cache_table.y;
}

// Two independent 32-bit hashes of a key (cell, level, axis): the slot and the fingerprint.
uint cache_mix(uint x)
{
    x ^= x >> 16;
    x *= 0x7feb352du;
    x ^= x >> 15;
    x *= 0x846ca68bu;
    x ^= x >> 16;
    return x;
}

uint2 cache_hashes(int3 cell, uint level, uint axis)
{
    uint a = cache_mix(asuint(cell.x) ^ 0x9e3779b9u);
    a = cache_mix(a ^ asuint(cell.y) * 0x85ebca6bu);
    a = cache_mix(a ^ asuint(cell.z) * 0xc2b2ae35u);
    a = cache_mix(a ^ (level << 3 | axis) * 0x27d4eb2fu);
    uint b = cache_mix(a ^ 0x68e31da4u);
    // Fingerprints are never empty or a tombstone.
    return uint2(a, max(b, 2u));
}

// The level of detail (fractional) of a point at distance `d` from the camera.
float cache_level(float d)
{
    return log2(max(d, frame.gi_cache_grid.y) / frame.gi_cache_grid.y);
}

float cache_cell_size(uint level)
{
    return frame.gi_cache_grid.x * float(1u << level);
}

// Axis direction `axis` (0..5: +x, -x, +y, -y, +z, -z).
float3 cache_axis_direction(uint axis)
{
    float3 d = 0.0;
    d[axis >> 1] = (axis & 1) != 0 ? -1.0 : 1.0;
    return d;
}

// A unit vector in 32 bits (octahedral, 16 bits an axis).
uint cache_pack_normal(float3 n)
{
    float l1 = abs(n.x) + abs(n.y) + abs(n.z);
    n = l1 > 0.0 ? n / l1 : float3(0.0, 0.0, 1.0);
    float2 e = n.z >= 0.0 ? n.xy : (1.0 - abs(n.yx)) * select(n.xy >= 0.0, 1.0, -1.0);
    uint2 q = uint2(round(saturate(e * 0.5 + 0.5) * 65535.0));
    return q.x | (q.y << 16);
}

float3 cache_unpack_normal(uint packed)
{
    float2 e = float2(packed & 0xFFFF, packed >> 16) / 65535.0 * 2.0 - 1.0;
    float3 n = float3(e, 1.0 - abs(e.x) - abs(e.y));
    if (n.z < 0.0)
    {
        n.xy = (1.0 - abs(n.yx)) * select(n.xy >= 0.0, 1.0, -1.0);
    }
    return normalize(n);
}

// An orthonormal basis around unit `n` (Duff et al. 2017, as `rt_basis`, which is declared after
// this file): tangent, bitangent.
void cache_basis(float3 n, out float3 t, out float3 b)
{
    float s = n.z >= 0.0 ? 1.0 : -1.0;
    float a = -1.0 / (s + n.z);
    float k = n.x * n.y * a;
    t = float3(1.0 + s * n.x * n.x * a, s * k, -s * n.x);
    b = float3(k, s + n.y * n.y * a, -n.y);
}

// A unit vector in 26 bits (octahedral, 13 bits an axis), for claims.
uint cache_claim_normal(float3 n)
{
    float l1 = abs(n.x) + abs(n.y) + abs(n.z);
    n = l1 > 0.0 ? n / l1 : float3(0.0, 0.0, 1.0);
    float2 e = n.z >= 0.0 ? n.xy : (1.0 - abs(n.yx)) * select(n.xy >= 0.0, 1.0, -1.0);
    uint2 q = uint2(round(saturate(e * 0.5 + 0.5) * 8191.0));
    return q.x | (q.y << 13);
}

float3 cache_claim_unpack_normal(uint packed)
{
    float2 e = float2(packed & 8191, (packed >> 13) & 8191) / 8191.0 * 2.0 - 1.0;
    float3 n = float3(e, 1.0 - abs(e.x) - abs(e.y));
    if (n.z < 0.0)
    {
        n.xy = (1.0 - abs(n.yx)) * select(n.xy >= 0.0, 1.0, -1.0);
    }
    return normalize(n);
}

// A claim on an entry, packed in 64 bits so the least is the best: whether the view shows the
// surface point (1 bit, 0: it does) and how far it is from the cell's centre (3 bits, quarters
// of the cell size, `centre_distance` in cell sizes), then the point as its offset (from the
// cell's centre, or for a placed entry's lease from its position) along
// the claim's normal (16 bits) and across it (9 bits each) from the centre, over 2 cell sizes
// either way, and the normal (26 bits). The offset along the normal is solved for the point to
// lie on the surface's plane, so quantizing the rest moves it within the plane only.
uint64_t cache_claim_pack(float3 offset, float3 geometric, float size, float centre_distance)
{
    uint normal_bits = cache_claim_normal(geometric);
    float3 n = cache_claim_unpack_normal(normal_bits);
    float3 t;
    float3 b;
    cache_basis(n, t, b);
    float3 o = offset / size;
    uint2 q = uint2(round(saturate(float2(dot(o, t), dot(o, b)) * 0.25 + 0.5) * 511.0));
    float2 across = (float2(q) / 511.0 - 0.5) * 4.0;
    // On the plane through `o` with normal `geometric`: dot(n d + t u + b v - o, geometric) = 0.
    float along = (dot(o, geometric) - across.x * dot(t, geometric) - across.y * dot(b, geometric)) / max(dot(n, geometric), 1e-3);
    uint d = uint(round(saturate(along * 0.25 + 0.5) * 65535.0));
    uint near = (cache_claim_view ? 0u : 8u) | min(uint(centre_distance * 4.0), 7u);
    uint hi = (near << 28) | (d << 12) | (q.x << 3) | (q.y >> 6);
    uint lo = ((q.y & 63) << 26) | normal_bits;
    return (uint64_t(hi) << 32) | uint64_t(lo);
}

// The surface point (an offset from the cell's centre) and normal a claim packed.
void cache_claim_unpack(uint64_t claim, float size, out float3 offset, out float3 geometric)
{
    uint hi = uint(claim >> 32);
    uint lo = uint(claim);
    geometric = cache_claim_unpack_normal(lo & 0x3FFFFFF);
    float3 t;
    float3 b;
    cache_basis(geometric, t, b);
    float along = (float((hi >> 12) & 0xFFFF) / 65535.0 - 0.5) * 4.0;
    uint2 q = uint2((hi >> 3) & 511, ((hi & 7) << 6) | (lo >> 26));
    float2 across = (float2(q) / 511.0 - 0.5) * 4.0;
    offset = (geometric * along + t * across.x + b * across.y) * size;
}

// Whether nothing lies between surface points `a` and `b` (normals `na`, `nb`), each lifted a
// little off its surface.
bool cache_points_see(float3 a, float3 na, float3 b, float3 nb)
{
    float3 from = a + na * 0.01;
    float3 d = b + nb * 0.01 - from;
    float len = length(d);
    if (len < 1e-3)
    {
        return true;
    }
    RaytracingAccelerationStructure scene = ResourceDescriptorHeap[frame.rt.x];
    RayDesc ray;
    ray.Origin = from;
    ray.Direction = d / len;
    ray.TMin = 0.0;
    ray.TMax = len;
    RayQuery<RAY_FLAG_FORCE_OPAQUE | RAY_FLAG_ACCEPT_FIRST_HIT_AND_END_SEARCH | RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES> q;
    q.TraceRayInline(scene, RAY_FLAG_NONE, 0xFF, ray);
    q.Proceed();
    return q.CommittedStatus() != COMMITTED_TRIANGLE_HIT;
}

// A lookup that allocates claims the entry at `slot` for the key (cell, level, axis) with its
// surface point, until the entry is placed: its position the cell's centre meanwhile, its axis,
// level and whether a primary lookup saw it in `flags`, the claim kept if it is the best yet.
void cache_claim(uint slot, int3 cell, uint level, uint axis, float3 surface, float3 geometric)
{
    RWStructuredBuffer<GpuCacheEntry> entries = cache_entries();
    uint flags = entries[slot].flags;
    float size = cache_cell_size(level);
    float3 centre = (float3(cell) + 0.5) * size;
    float centre_distance = length(surface - centre) / size;
    if ((flags & CACHE_PLACED) != 0)
    {
        // Its lease (CACHE_OPEN): primary lookups confirm it or claim it.
        if ((flags & (CACHE_OPEN | CACHE_CONFIRMED)) != CACHE_OPEN || cache_insert_flags != 0)
        {
            return;
        }
        float3 position = entries[slot].position;
        float3 offset = surface - position;
        float3 placed_normal = cache_unpack_normal(entries[slot].normal);
        // Its own surface: the same plane (off it by under CACHE_CONFIRM_DISTANCE cells, facing
        // the same way), anywhere in the cell's reach.
        if (abs(dot(offset, placed_normal)) < CACHE_CONFIRM_DISTANCE * size && dot(placed_normal, geometric) > 0.9
            && (!cache_confirm_ray || cache_points_see(surface, geometric, position, placed_normal)))
        {
            InterlockedOr(entries[slot].flags, CACHE_CONFIRMED);
        }
        else if (all(abs(offset) < 1.9 * size))
        {
            InterlockedMax(cache_claims()[slot], ~cache_claim_pack(offset, geometric, size, centre_distance));
        }
        return;
    }
    entries[slot].position = centre;
    entries[slot].last_used = cache_frame();
    InterlockedOr(entries[slot].flags, axis | (level << CACHE_LEVEL_SHIFT) | (cache_insert_flags == 0 ? CACHE_PRIMARY_SEEN : 0));
    InterlockedMax(cache_claims()[slot], ~cache_claim_pack(surface - centre, geometric, size, centre_distance));
}

// The slot holding key (cell, level, axis), or ~0 if there is none (or the table is too full
// around it). With `insert`, a missing key takes the first free slot on its probe sequence (a
// tombstone or the empty slot that ends it, once the whole sequence is known not to hold the key:
// never a second copy; a slot another key took first sends it looking again), and the lookup
// claims the entry with `surface` (and `geometric`) as the point its own rays leave from.
uint cache_find(int3 cell, uint level, uint axis, bool insert, float3 surface, float3 geometric)
{
    RWStructuredBuffer<uint> keys = cache_keys();
    uint2 h = cache_hashes(cell, level, axis);
    uint mask = frame.gi_cache_table.x;
    for (uint attempt = 0; attempt < 4; attempt++)
    {
        uint free_slot = ~0u;
        uint free_key = CACHE_EMPTY;
        uint found = ~0u;
        for (uint i = 0; i < CACHE_PROBES; i++)
        {
            uint slot = (h.x + i) & mask;
            uint key = keys[slot];
            if (key == h.y)
            {
                found = slot;
                break;
            }
            if (key == CACHE_TOMBSTONE && free_slot == ~0u)
            {
                free_slot = slot;
                free_key = key;
            }
            if (key == CACHE_EMPTY)
            {
                if (free_slot == ~0u)
                {
                    free_slot = slot;
                    free_key = key;
                }
                break;
            }
        }
        if (found == ~0u && insert && free_slot != ~0u)
        {
            uint previous;
            InterlockedCompareExchange(keys[free_slot], free_key, h.y, previous);
            if (previous == free_key || previous == h.y)
            {
                // Ours, or the same key's from another thread this frame.
                found = free_slot;
            }
            else
            {
                // Another key took it: look again.
                continue;
            }
        }
        if (found != ~0u && insert)
        {
            cache_claim(found, cell, level, axis, surface, geometric);
        }
        return found;
    }
    return ~0u;
}

// The cache's light at one level: irradiance along `n` (diffuse) and along `r` (specular, the
// irradiance a surface facing the reflection would get), each weighted over the axes by the
// squared components, and how much of it is trusted (0..1).
//
// Trilinear over the 8 cells around the point (offset half a cell along the geometric normal,
// into the open): no cell edges on screen. Each neighbour is weighed by how near its entry's
// surface point lies to the shaded surface's plane, so the cells of a parallel surface a cell
// away (the other side of a thin wall, a floor below) add nothing. Trust is the share of the
// weight held by trusted entries (from their updates), counting missing entries as untrusted
// and those off the plane not at all.
struct CacheLevelLight
{
    float3 diffuse;
    float3 specular;
    float trust;
};

// A lookup that inserts marks what it reads as used this frame (unless `cache_marks` is off),
// and a primary lookup notes it saw an unplaced entry or promotes a secondary one.
void cache_mark(RWStructuredBuffer<GpuCacheEntry> entries, uint slot, GpuCacheEntry e)
{
    if (!cache_inserts || !cache_marks)
    {
        return;
    }
    if (e.last_used != cache_frame())
    {
        entries[slot].last_used = cache_frame();
    }
    if (cache_insert_flags == 0)
    {
        if ((e.flags & CACHE_PLACED) == 0)
        {
            InterlockedOr(entries[slot].flags, CACHE_PRIMARY_SEEN);
        }
        else if ((e.flags & CACHE_SECONDARY) != 0)
        {
            InterlockedAnd(entries[slot].flags, ~CACHE_SECONDARY);
        }
    }
}

CacheLevelLight cache_level_light(float3 p, float3 geometric, float3 n, float3 r, uint level)
{
    CacheLevelLight o = (CacheLevelLight)0;
    float size = cache_cell_size(level);
    float3 grid = (p + geometric * (0.5 * size)) / size - 0.5;
    int3 base = int3(floor(grid));
    float3 f = grid - float3(base);
    RWStructuredBuffer<GpuCacheEntry> entries = cache_entries();
    float3 n2 = n * n;
    float3 r2 = r * r;
    float3 diffuse = 0.0;
    float3 specular = 0.0;
    float diffuse_weight = 0.0;
    float specular_weight = 0.0;
    // The diffuse lookup's weight held by trusted entries, and its weight on the plane.
    float trusted = 0.0;
    float counted = 0.0;
    for (uint corner = 0; corner < 8; corner++)
    {
        uint3 o3 = uint3(corner & 1, (corner >> 1) & 1, corner >> 2);
        float3 w3 = select(o3 != 0, f, 1.0 - f);
        float wc = w3.x * w3.y * w3.z;
        if (wc < 1e-4)
        {
            continue;
        }
        int3 cell = base + int3(o3);
        [unroll]
        for (uint a = 0; a < 3; a++)
        {
            // The axis direction facing the normal and the one facing the reflection (often the
            // same).
            uint axis_n = a * 2 + (n[a] < 0.0 ? 1 : 0);
            uint axis_r = a * 2 + (r[a] < 0.0 ? 1 : 0);
            [unroll]
            for (uint k = 0; k < 2; k++)
            {
                uint axis = k == 0 ? axis_n : axis_r;
                if (k == 1 && axis_r == axis_n)
                {
                    continue;
                }
                float wn = axis == axis_n ? n2[a] : 0.0;
                float wr = axis == axis_r ? r2[a] : 0.0;
                if (wn + wr < 1e-3)
                {
                    continue;
                }
                // Only the normal's axes allocate: an entry for a reflection's axis at this point
                // would face away from its surface (and multiply the table's entries).
                uint slot = cache_find(cell, level, axis, cache_inserts && wn > 0.0, p, geometric);
                if (slot == ~0u)
                {
                    counted += wc * wn;
                    continue;
                }

                GpuCacheEntry e = entries[slot];
                cache_mark(entries, slot, e);
                // Not placed yet (claimed this frame or since the last maintain): missing.
                if ((e.flags & CACHE_PLACED) == 0)
                {
                    counted += wc * wn;
                    continue;
                }
                float plane = saturate(1.0 - abs(dot(e.position - p, geometric)) / size);
                float trust = saturate(float(e.updates) / CACHE_TRUSTED_UPDATES);
                float w = wc * plane;
                diffuse += e.irradiance * (w * wn * trust);
                specular += e.irradiance * (w * wr * trust);
                diffuse_weight += w * wn * trust;
                specular_weight += w * wr * trust;
                trusted += w * wn * trust;
                counted += w * wn;
            }
        }
    }
    o.diffuse = diffuse_weight > 0.0 ? diffuse / diffuse_weight : 0.0;
    o.specular = specular_weight > 0.0 ? specular / specular_weight : o.diffuse;
    o.trust = counted > 0.0 ? trusted / counted : 0.0;
    return o;
}

// The cache's light at a surface point (as `gi_light` returns it): the two levels around its
// distance blended by the fraction, and where they are not trusted yet the next coarser one.
// Coverage is how much is trusted; the caller takes the sky for the rest.
GiLight cache_light_sampled(float3 p, float3 geometric, float3 n);

GiLight cache_light(float3 p, float3 geometric, float3 n, float3 r)
{
    if (cache_sampled)
    {
        return cache_light_sampled(p, geometric, n);
    }
    float x = min(cache_level(distance(p, frame.camera.xyz)), float(CACHE_MAX_LEVEL - 2));
    uint level = uint(x);
    float t = x - float(level);
    CacheLevelLight a = cache_level_light(p, geometric, n, r, level);
    CacheLevelLight b = cache_level_light(p, geometric, n, r, level + 1);
    // The finer level's untrusted share falls to the coarser one, and what neither covers to the
    // next coarser still.
    float wa = (1.0 - t) * a.trust;
    float wb = (t + (1.0 - t) * (1.0 - a.trust)) * b.trust;
    float trust = wa + wb;
    float3 diffuse = a.diffuse * wa + b.diffuse * wb;
    float3 specular = a.specular * wa + b.specular * wb;
    if (trust < 0.999)
    {
        CacheLevelLight c = cache_level_light(p, geometric, n, r, level + 2);
        float wc = (1.0 - trust) * c.trust;
        diffuse += c.diffuse * wc;
        specular += c.specular * wc;
        trust += wc;
    }
    GiLight o;
    o.coverage = saturate(trust);
    o.diffuse = trust > 0.0 ? diffuse / trust : 0.0;
    o.specular = trust > 0.0 ? specular / trust : 0.0;
    return o;
}

// One sample of `cache_light`'s diffuse light, for ray ends (the screen probes' and the cache's
// own update rays; id Tech 8 reads one cell at one level per ray end): their values are averaged
// over many rays and frames, and the full lookup (two or three levels, eight corners, up to six
// axes: dozens of probed slots) was 85 % of the screen probes' trace. Each choice is made at
// random with the full lookup's weights, so the mean is the same:
// - the level: the two around the distance by the fraction;
// - the corner: the grid position jittered by a uniform offset, then floored (trilinear weights);
// - the axis: by the squared normal (the ambient cube's weights);
// - an entry off the point's plane is kept with the plane weight, else another corner is tried;
// - an entry is kept with its trust, else (or when missing) the next coarser level is read, and
//   past three levels nothing (the caller takes the sky).
// Missing entries are inserted as by the full lookup (one a ray end rather than up to 48).
// Reading all of a cell's axes rather than one cost more and changed no stability path.
// `cache_seed` must be set per ray; the specular is the diffuse.
float cache_random()
{
    cache_seed = cache_mix(cache_seed + 0x9e3779b9u);
    return float(cache_seed >> 8) / 16777216.0;
}

GiLight cache_light_sampled(float3 p, float3 geometric, float3 n)
{
    GiLight o = (GiLight)0;
    RWStructuredBuffer<GpuCacheEntry> entries = cache_entries();
    float x = min(cache_level(distance(p, frame.camera.xyz)), float(CACHE_MAX_LEVEL - 2));
    uint level = min(uint(x + cache_random()), CACHE_MAX_LEVEL - 2);
    float3 n2 = n * n;
    for (uint step = 0; step < 3; step++, level++)
    {
        float size = cache_cell_size(level);
        float3 grid = (p + geometric * (0.5 * size)) / size - 0.5;
        bool coarser = false;
        for (uint attempt = 0; attempt < 2 && !coarser; attempt++)
        {
            int3 cell = int3(floor(grid + float3(cache_random(), cache_random(), cache_random())));
            float pick = cache_random() * (n2.x + n2.y + n2.z);
            uint a = pick < n2.x ? 0 : (pick < n2.x + n2.y ? 1 : 2);
            uint axis = a * 2 + (n[a] < 0.0 ? 1 : 0);
            uint slot = cache_find(cell, level, axis, cache_inserts, p, geometric);
            if (slot == ~0u)
            {
                coarser = true;
                continue;
            }
            GpuCacheEntry e = entries[slot];
            cache_mark(entries, slot, e);
            if ((e.flags & CACHE_PLACED) == 0)
            {
                coarser = true;
                continue;
            }
            float plane = saturate(1.0 - abs(dot(e.position - p, geometric)) / size);
            if (cache_random() >= plane)
            {
                continue;
            }
            if (cache_random() >= saturate(float(e.updates) / CACHE_TRUSTED_UPDATES))
            {
                coarser = true;
                continue;
            }
            o.diffuse = e.irradiance;
            o.specular = e.irradiance;
            o.coverage = 1.0;
            return o;
        }
    }
    return o;
}
