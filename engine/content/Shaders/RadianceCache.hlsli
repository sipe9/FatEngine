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
// - Entries update themselves (`cache_update`): their own rays from the surface point that
//   allocated them, hit-shaded with the cache at the hits (a bounce a frame).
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
// in the table only while something else uses it (a secondary entry marks nothing used).
static const uint CACHE_SECONDARY = 8;

// Lookups in this pass allocate missing entries with these flags (CACHE_SECONDARY from update
// rays) and, with `cache_marks`, mark the ones they read as used. A primary lookup promotes a
// secondary entry it finds.
static bool cache_inserts = false;
static bool cache_marks = true;
static uint cache_insert_flags = 0;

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

// The slot holding key (cell, level, axis), or ~0 if there is none (or the table is too full
// around it). With `insert`, a missing key takes the first free slot on its probe sequence (a
// tombstone or the empty slot that ends it, once the whole sequence is known not to hold the key:
// never a second copy), with `surface` (and `geometric`) as the point its own rays leave from,
// and its axis and `cache_insert_flags` in `flags`.
uint cache_find(int3 cell, uint level, uint axis, bool insert, float3 surface, float3 geometric)
{
    RWStructuredBuffer<uint> keys = cache_keys();
    uint2 h = cache_hashes(cell, level, axis);
    uint mask = frame.gi_cache_table.x;
    uint free_slot = ~0u;
    uint free_key = CACHE_EMPTY;
    for (uint i = 0; i < CACHE_PROBES; i++)
    {
        uint slot = (h.x + i) & mask;
        uint key = keys[slot];
        if (key == h.y)
        {
            return slot;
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
    if (!insert || free_slot == ~0u)
    {
        return ~0u;
    }
    uint previous;
    InterlockedCompareExchange(keys[free_slot], free_key, h.y, previous);
    if (previous == free_key)
    {
        // Ours. Swept slots were zeroed, so readers see no updates until it has some.
        RWStructuredBuffer<GpuCacheEntry> entries = cache_entries();
        entries[free_slot].position = surface;
        entries[free_slot].normal = cache_pack_normal(geometric);
        entries[free_slot].last_used = cache_frame();
        entries[free_slot].flags = axis | cache_insert_flags;
        return free_slot;
    }
    // Another thread took the slot this frame: the same key (found next frame if not), or
    // another one (this lookup misses this frame).
    return previous == h.y ? free_slot : ~0u;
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
                if (cache_inserts && cache_marks)
                {
                    if (e.last_used != cache_frame())
                    {
                        entries[slot].last_used = cache_frame();
                    }
                    if ((e.flags & CACHE_SECONDARY) != 0 && cache_insert_flags == 0)
                    {
                        entries[slot].flags = e.flags & ~CACHE_SECONDARY;
                    }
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
GiLight cache_light(float3 p, float3 geometric, float3 n, float3 r)
{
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
