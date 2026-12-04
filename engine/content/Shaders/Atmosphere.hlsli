// Sky and atmosphere (M6.7; fe_render::atmosphere, Hillaire 2020): the model, the lookup tables'
// parameterizations and their sampling. The tables live in one buffer of float4
// (`frame.atmosphere.x`; written by AtmosphereLuts.hlsli), each for a sun of 1 lux outside the
// atmosphere: shading multiplies by `frame.atmosphere_sun.rgb`. Lengths in km in here.
// Needs `frame` (SceneFrame).
#pragma once

static const float ATMO_PI = 3.14159265358979;

// Table layout (fe_render::atmosphere: keep in step).
static const uint2 ATMO_TRANSMITTANCE_SIZE = uint2(256, 64);
static const uint2 ATMO_MULTISCATTER_SIZE = uint2(32, 32);
static const uint2 ATMO_SKY_VIEW_SIZE = uint2(192, 108);
static const uint3 ATMO_AERIAL_SIZE = uint3(32, 32, 32);
static const float ATMO_AERIAL_KM = 32.0;
static const uint2 ATMO_ENVIRONMENT_SIZE = uint2(64, 32);
static const uint ATMO_ENVIRONMENT_LEVELS = 6;
static const uint ATMO_TRANSMITTANCE_BASE = 0;
static const uint ATMO_MULTISCATTER_BASE = 16384;
static const uint ATMO_SKY_VIEW_BASE = 17408;
static const uint ATMO_AERIAL_BASE = 38144;
static const uint ATMO_ENVIRONMENT_BASE = 70912;
static const uint ATMO_IRRADIANCE_BASE = 73642;

// `frame.atmosphere.y` flags.
static const uint ATMO_ON = 1;
static const uint ATMO_FOG = 2;

struct AtmosphereModel
{
    float bottom;
    float top;
    float3 rayleigh;
    float rayleigh_height;
    float mie_scattering;
    float mie_absorption;
    float mie_height;
    float mie_g;
    float3 ozone;
    float ozone_center;
    float ozone_half_width;
    float3 albedo;
};

AtmosphereModel atmosphere_model()
{
    AtmosphereModel a;
    a.bottom = frame.atmosphere_planet.x;
    a.top = frame.atmosphere_planet.y;
    a.ozone_half_width = frame.atmosphere_planet.z;
    a.rayleigh = frame.atmosphere_rayleigh.rgb;
    a.rayleigh_height = frame.atmosphere_rayleigh.w;
    a.mie_scattering = frame.atmosphere_mie.x;
    a.mie_absorption = frame.atmosphere_mie.y;
    a.mie_height = frame.atmosphere_mie.z;
    a.mie_g = frame.atmosphere_mie.w;
    a.ozone = frame.atmosphere_ozone.rgb;
    a.ozone_center = frame.atmosphere_ozone.w;
    a.albedo = frame.atmosphere_ground.rgb;
    return a;
}

bool atmosphere_on()
{
    return (frame.atmosphere.y & ATMO_ON) != 0;
}

struct AtmosphereMedium
{
    float3 rayleigh;
    float mie;
    float3 extinction;
};

AtmosphereMedium atmosphere_medium(AtmosphereModel a, float h)
{
    h = max(h, 0.0);
    float rayleigh_density = exp(-h / a.rayleigh_height);
    float mie_density = exp(-h / a.mie_height);
    float ozone_density = max(0.0, 1.0 - abs(h - a.ozone_center) / a.ozone_half_width);
    AtmosphereMedium m;
    m.rayleigh = a.rayleigh * rayleigh_density;
    m.mie = a.mie_scattering * mie_density;
    m.extinction = m.rayleigh + (a.mie_scattering + a.mie_absorption) * mie_density + a.ozone * ozone_density;
    return m;
}

// The nearest distance along `d` (unit) from `p` to a sphere of `radius` around the planet's
// centre, if ahead; -1 otherwise.
float atmo_ray_sphere(float3 p, float3 d, float radius)
{
    float b = dot(p, d);
    float c = dot(p, p) - radius * radius;
    float disc = b * b - c;
    if (disc < 0.0)
    {
        return -1.0;
    }
    float s = sqrt(disc);
    float t0 = -b - s;
    float t1 = -b + s;
    return t0 >= 0.0 ? t0 : (t1 >= 0.0 ? t1 : -1.0);
}

// Distance along `d` (unit) from `p` to the ground, or -1 if the ray misses it: Bruneton's test
// on the ray's angle, which stays right at the surface (where `atmo_ray_sphere` in float32
// cannot tell a metre above the ground from on it).
float atmo_ground_distance(float3 p, float3 d, float bottom)
{
    float r = length(p);
    float mu = dot(p, d) / r;
    float disc = r * r * (mu * mu - 1.0) + bottom * bottom;
    if (mu >= 0.0 || disc < 0.0)
    {
        return -1.0;
    }
    return max(-r * mu - sqrt(disc), 0.0);
}

// Distance along `d` from `p` (inside the atmosphere) to its top.
float atmo_top_distance(float3 p, float3 d, float top)
{
    float r = length(p);
    float mu = dot(p, d) / r;
    return max(-r * mu + sqrt(max(r * r * (mu * mu - 1.0) + top * top, 0.0)), 0.0);
}

float rayleigh_phase(float c)
{
    return 3.0 / (16.0 * ATMO_PI) * (1.0 + c * c);
}

// Cornette-Shanks.
float mie_phase(float g, float c)
{
    float k = 3.0 / (8.0 * ATMO_PI) * (1.0 - g * g) / (2.0 + g * g);
    return k * (1.0 + c * c) / pow(max(1.0 + g * g - 2.0 * g * c, 1e-6), 1.5);
}

float henyey_greenstein(float g, float c)
{
    float d = max(1.0 + g * g - 2.0 * g * c, 1e-6);
    return (1.0 - g * g) / (4.0 * ATMO_PI * d * sqrt(d));
}

// Bilinear lookup of a 2D table of `size` at `base`; `unit` in [0, 1]² maps onto texel centres
// (0 the first, 1 the last). B: StructuredBuffer<float4> or RWStructuredBuffer<float4>.
template<typename B>
float4 atmo_table(B table, uint base, uint2 size, float2 unit)
{
    float2 at = saturate(unit) * float2(size - 1);
    uint2 lo = min(uint2(at), size - 2);
    float2 f = at - float2(lo);
    uint i = base + lo.y * size.x + lo.x;
    float4 a = lerp(table[i], table[i + 1], f.x);
    float4 b = lerp(table[i + size.x], table[i + size.x + 1], f.x);
    return lerp(a, b, f.y);
}

// Transmittance table (Bruneton's parameterization; rays that do not meet the ground).
float2 transmittance_unit(AtmosphereModel a, float r, float mu)
{
    float h = sqrt(a.top * a.top - a.bottom * a.bottom);
    float rho = sqrt(max(r * r - a.bottom * a.bottom, 0.0));
    float disc = r * r * (mu * mu - 1.0) + a.top * a.top;
    float d = max(0.0, -r * mu + sqrt(max(disc, 0.0)));
    float d_min = a.top - r;
    float d_max = rho + h;
    return float2((d - d_min) / max(d_max - d_min, 1e-6), rho / h);
}

void transmittance_r_mu(AtmosphereModel a, float2 unit, out float r, out float mu)
{
    float h = sqrt(a.top * a.top - a.bottom * a.bottom);
    float rho = h * unit.y;
    r = sqrt(rho * rho + a.bottom * a.bottom);
    float d_min = a.top - r;
    float d_max = rho + h;
    float d = d_min + unit.x * (d_max - d_min);
    mu = d == 0.0 ? 1.0 : (h * h - rho * rho - d * d) / (2.0 * r * d);
    mu = clamp(mu, -1.0, 1.0);
}

template<typename B>
float3 atmo_transmittance(B table, AtmosphereModel a, float r, float mu)
{
    return atmo_table(table, ATMO_TRANSMITTANCE_BASE, ATMO_TRANSMITTANCE_SIZE, transmittance_unit(a, r, mu)).rgb;
}

// Multiple scattering (Ψ_ms) over (μ_s, altitude).
template<typename B>
float3 atmo_multiscatter(B table, AtmosphereModel a, float r, float mu_s)
{
    float2 unit = float2(mu_s * 0.5 + 0.5, (r - a.bottom) / (a.top - a.bottom));
    return atmo_table(table, ATMO_MULTISCATTER_BASE, ATMO_MULTISCATTER_SIZE, unit).rgb;
}

// Sky view table: across, the azimuth from the sun (non-linear, finer towards it); down, the
// zenith angle (the upper half above the horizon, finer towards it, the lower half the ground).
float2 sky_view_unit(AtmosphereModel a, float r, float view_zenith_cos, float light_view_cos, bool ground)
{
    float v_horizon = sqrt(max(r * r - a.bottom * a.bottom, 0.0));
    float beta = acos(clamp(v_horizon / r, -1.0, 1.0));
    float zenith_horizon = ATMO_PI - beta;
    float angle = acos(clamp(view_zenith_cos, -1.0, 1.0));
    float v;
    if (!ground)
    {
        float c = 1.0 - saturate(angle / zenith_horizon);
        v = (1.0 - sqrt(c)) * 0.5;
    }
    else
    {
        float c = saturate((angle - zenith_horizon) / max(beta, 1e-6));
        v = sqrt(c) * 0.5 + 0.5;
    }
    float u = sqrt(saturate(-light_view_cos * 0.5 + 0.5));
    return float2(u, v);
}

void sky_view_angles(AtmosphereModel a, float r, float2 unit, out float view_zenith_cos, out float light_view_cos)
{
    float v_horizon = sqrt(max(r * r - a.bottom * a.bottom, 0.0));
    float beta = acos(clamp(v_horizon / r, -1.0, 1.0));
    float zenith_horizon = ATMO_PI - beta;
    float angle;
    if (unit.y < 0.5)
    {
        float c = 1.0 - 2.0 * unit.y;
        c = 1.0 - c * c;
        angle = zenith_horizon * c;
    }
    else
    {
        float c = unit.y * 2.0 - 1.0;
        angle = zenith_horizon + beta * c * c;
    }
    view_zenith_cos = cos(angle);
    float u = unit.x * unit.x;
    light_view_cos = -(u * 2.0 - 1.0);
}

// The camera in the planet's frame (km from its centre), and the scale from metres to km.
float3 atmo_camera()
{
    return frame.atmosphere_camera.xyz;
}

// A world position (metres) in the planet's frame.
float3 atmo_position(float3 world)
{
    return atmo_camera() + (world - frame.camera.xyz) * frame.atmosphere_camera.w;
}

// The sky's luminance along `dir` from the camera (per lux of sun outside the atmosphere),
// ground included below the horizon, no sun disc.
template<typename B>
float3 sky_view_luminance(B table, AtmosphereModel a, float3 dir)
{
    float3 cam = atmo_camera();
    float r = length(cam);
    float3 up = cam / r;
    float3 sun = frame.sun_direction.xyz;
    float view_zenith_cos = dot(dir, up);
    float3 dir_h = dir - up * view_zenith_cos;
    float3 sun_h = sun - up * dot(sun, up);
    float lh = dot(dir_h, dir_h) * dot(sun_h, sun_h);
    float light_view_cos = lh > 1e-12 ? dot(dir_h, sun_h) * rsqrt(lh) : 1.0;
    bool ground = atmo_ground_distance(cam, dir, a.bottom) >= 0.0;
    float2 unit = sky_view_unit(a, r, view_zenith_cos, light_view_cos, ground);
    return atmo_table(table, ATMO_SKY_VIEW_BASE, ATMO_SKY_VIEW_SIZE, unit).rgb;
}

// Latitude-longitude directions of the environment: u around +Y from +X towards +Z, v from +Y
// (0) down to -Y (1).
float3 environment_direction(float2 uv)
{
    float phi = 2.0 * ATMO_PI * uv.x;
    float theta = ATMO_PI * uv.y;
    float s = sin(theta);
    return float3(s * cos(phi), cos(theta), s * sin(phi));
}

float2 environment_uv(float3 d)
{
    float phi = atan2(d.z, d.x);
    return float2(frac(phi / (2.0 * ATMO_PI) + 1.0), acos(clamp(d.y, -1.0, 1.0)) / ATMO_PI);
}

uint environment_level_base(uint level)
{
    uint base = ATMO_ENVIRONMENT_BASE;
    for (uint k = 0; k < level; k++)
    {
        base += (ATMO_ENVIRONMENT_SIZE.x >> k) * (ATMO_ENVIRONMENT_SIZE.y >> k);
    }
    return base;
}

// Bilinear in one environment level, wrapping around in longitude.
template<typename B>
float3 environment_level(B table, uint level, float2 uv)
{
    uint2 size = uint2(ATMO_ENVIRONMENT_SIZE.x >> level, ATMO_ENVIRONMENT_SIZE.y >> level);
    uint base = environment_level_base(level);
    float2 at = uv * float2(size) - 0.5;
    float x0f = floor(at.x);
    float fx = at.x - x0f;
    int x0 = int(x0f);
    uint xa = uint((x0 % int(size.x) + int(size.x)) % int(size.x));
    uint xb = (xa + 1) % size.x;
    float yc = clamp(at.y, 0.0, float(size.y - 1));
    uint ya = min(uint(yc), size.y - 1);
    uint yb = min(ya + 1, size.y - 1);
    float fy = yc - float(ya);
    float3 top = lerp(table[base + ya * size.x + xa].rgb, table[base + ya * size.x + xb].rgb, fx);
    float3 bottom = lerp(table[base + yb * size.x + xa].rgb, table[base + yb * size.x + xb].rgb, fx);
    return lerp(top, bottom, fy);
}

// The sky's prefiltered luminance around a reflection `r` for a GGX lobe of perceptual
// `roughness` (per lux of sun outside).
float3 sky_specular(float3 r, float roughness)
{
    StructuredBuffer<float4> table = ResourceDescriptorHeap[frame.atmosphere.x];
    float2 uv = environment_uv(r);
    float level = saturate(roughness) * float(ATMO_ENVIRONMENT_LEVELS - 1);
    uint lo = min(uint(level), ATMO_ENVIRONMENT_LEVELS - 2);
    return lerp(environment_level(table, lo, uv), environment_level(table, lo + 1, uv), level - float(lo));
}

// The real spherical harmonics of bands 0-2 at a unit direction.
void sh9_basis(float3 d, out float b[9])
{
    b[0] = 0.282095;
    b[1] = 0.488603 * d.y;
    b[2] = 0.488603 * d.z;
    b[3] = 0.488603 * d.x;
    b[4] = 1.092548 * d.x * d.y;
    b[5] = 1.092548 * d.y * d.z;
    b[6] = 0.315392 * (3.0 * d.z * d.z - 1.0);
    b[7] = 1.092548 * d.x * d.z;
    b[8] = 0.546274 * (d.x * d.x - d.y * d.y);
}

// The sky's irradiance on a surface facing `n` (per lux of sun outside).
float3 sky_irradiance(float3 n)
{
    StructuredBuffer<float4> table = ResourceDescriptorHeap[frame.atmosphere.x];
    float b[9];
    sh9_basis(n, b);
    float3 e = 0.0;
    [unroll]
    for (uint i = 0; i < 9; i++)
    {
        e += table[ATMO_IRRADIANCE_BASE + i].rgb * b[i];
    }
    return max(e, 0.0);
}

// The sky's average luminance over the sphere (per lux of sun outside): from the irradiance's
// first coefficient (π times the luminance's).
float3 sky_average()
{
    StructuredBuffer<float4> table = ResourceDescriptorHeap[frame.atmosphere.x];
    return table[ATMO_IRRADIANCE_BASE].rgb * (0.282095 / ATMO_PI);
}

// Aerial perspective between the camera and `world`: in-scattered luminance (per lux of sun
// outside; rgb) and the transmittance (a). Slices are quadratic in depth.
float4 aerial_perspective(float3 world)
{
    float4 clip = mul(frame.view_projection, float4(world, 1.0));
    float2 ndc = clip.xy / max(clip.w, 1e-6);
    float2 uv = float2(ndc.x * 0.5 + 0.5, 0.5 - ndc.y * 0.5);
    float km = length(world - frame.camera.xyz) * frame.atmosphere_camera.w;
    // Slice i holds the integral up to ATMO_AERIAL_KM · ((i + 1) / slices)².
    float s = sqrt(saturate(km / ATMO_AERIAL_KM)) * float(ATMO_AERIAL_SIZE.z) - 1.0;
    StructuredBuffer<float4> table = ResourceDescriptorHeap[frame.atmosphere.x];
    float2 unit = saturate(uv * float2(ATMO_AERIAL_SIZE.xy) - 0.5) / float2(ATMO_AERIAL_SIZE.xy - 1);
    uint slice_size = ATMO_AERIAL_SIZE.x * ATMO_AERIAL_SIZE.y;
    float4 empty = float4(0.0, 0.0, 0.0, 1.0);
    if (s < 0.0)
    {
        float4 first = atmo_table(table, ATMO_AERIAL_BASE, ATMO_AERIAL_SIZE.xy, unit);
        return lerp(empty, first, s + 1.0);
    }
    uint lo = min(uint(s), ATMO_AERIAL_SIZE.z - 2);
    float f = saturate(s - float(lo));
    float4 a = atmo_table(table, ATMO_AERIAL_BASE + lo * slice_size, ATMO_AERIAL_SIZE.xy, unit);
    float4 b = atmo_table(table, ATMO_AERIAL_BASE + (lo + 1) * slice_size, ATMO_AERIAL_SIZE.xy, unit);
    return lerp(a, b, f);
}

// Exponential height fog along `dir` (unit) from the camera, between `from` and `to` metres:
// in-scattered luminance (pre-exposed; rgb) and transmittance (a). `frame.fog`: density per metre
// at height, height, falloff per metre, anisotropy.
float4 height_fog_segment(float3 dir, float from, float to)
{
    float density = frame.fog.x;
    float falloff = frame.fog.z;
    float distance = max(to - from, 0.0);
    float base = density * exp(-falloff * (frame.camera.y + dir.y * from - frame.fog.y));
    float k = falloff * dir.y * distance;
    float shape = abs(k) > 1e-4 ? (1.0 - exp(-k)) / k : 1.0;
    float t = exp(-base * distance * shape);
    // In-scattering: the sky's average luminance and the sun's light at the camera (no shadows).
    float3 ambient = atmosphere_on() ? sky_average() * frame.atmosphere_sun.rgb : frame.sky.rgb;
    float3 sun = frame.sun_illuminance.rgb * henyey_greenstein(frame.fog.w, dot(dir, frame.sun_direction.xyz));
    float3 inscatter = frame.fog_albedo.rgb * (ambient + sun) * frame.sun_direction.w;
    return float4(inscatter * (1.0 - t), t);
}

// Height fog from the camera over `distance` metres along `dir` (unit).
float4 height_fog(float3 dir, float distance)
{
    return height_fog_segment(dir, 0.0, distance);
}

// ---------------------------------------------------------------------------------------------
// Volumetric fog (M7.8, fe_render::fog): froxels of `frame.fog_grid.w` pixels square, in
// `frame.fog_grid.z` slices quadratic in view depth up to `frame.fog_params.x` metres; slices
// side by side in rows of FOG_ATLAS_COLUMNS in one texture. The integrated volume holds, per
// froxel, the light scattered towards the camera between it and the froxel's far side
// (pre-exposed) and the transmittance over that.

static const uint FOG_VOLUME_ON = 1;
static const uint FOG_VOLUME_HISTORY = 2;
static const uint FOG_ATLAS_COLUMNS = 8;

bool fog_volume_on()
{
    return (frame.fog_volume.w & FOG_VOLUME_ON) != 0;
}

// The view depth of slice boundary `s` (0: the camera; a fraction is in between).
float fog_slice_depth(float s)
{
    float u = s / float(frame.fog_grid.z);
    return frame.fog_params.x * u * u;
}

// The slice coordinate of view depth `depth` (the inverse of `fog_slice_depth`).
float fog_slice_of(float depth)
{
    return sqrt(max(depth, 0.0) / frame.fog_params.x) * float(frame.fog_grid.z);
}

// Where froxel `xy` of slice `s` sits in the volume's textures.
int2 fog_texel(uint2 xy, uint s)
{
    return int2((s % FOG_ATLAS_COLUMNS) * frame.fog_grid.x + xy.x, (s / FOG_ATLAS_COLUMNS) * frame.fog_grid.y + xy.y);
}

// Slice `s` of `volume` between froxels at froxel coordinates `f` (centres at +0.5), clamped
// to the grid.
float4 fog_slice_bilinear(RWTexture2D<float4> volume, float2 f, uint s)
{
    float2 p = clamp(f - 0.5, 0.0, float2(frame.fog_grid.xy) - 1.0);
    uint2 a = uint2(p);
    uint2 b = min(a + 1, frame.fog_grid.xy - 1);
    float2 t = p - float2(a);
    float4 v00 = volume[fog_texel(a, s)];
    float4 v10 = volume[fog_texel(uint2(b.x, a.y), s)];
    float4 v01 = volume[fog_texel(uint2(a.x, b.y), s)];
    float4 v11 = volume[fog_texel(b, s)];
    return lerp(lerp(v00, v10, t.x), lerp(v01, v11, t.x), t.y);
}

// `volume` between froxels at froxel coordinates `c` (z a slice coordinate; centres at +0.5).
float4 fog_trilinear(RWTexture2D<float4> volume, float3 c)
{
    float z = clamp(c.z - 0.5, 0.0, float(frame.fog_grid.z) - 1.0);
    uint s = uint(z);
    float4 a = fog_slice_bilinear(volume, c.xy, s);
    float4 b = fog_slice_bilinear(volume, c.xy, min(s + 1, frame.fog_grid.z - 1));
    return lerp(a, b, z - float(s));
}

// Slice `s` of the integrated volume between froxels at froxel coordinates `f`, by the sampler
// (`f` held within the slice's froxel centres, so no neighbouring slice bleeds in).
float4 fog_volume_slice(Texture2D<float4> volume, SamplerState linear_clamp, float2 f, uint s)
{
    float2 grid = float2(frame.fog_grid.xy);
    float2 atlas = grid * float2(FOG_ATLAS_COLUMNS, (frame.fog_grid.z + FOG_ATLAS_COLUMNS - 1) / FOG_ATLAS_COLUMNS);
    float2 origin = float2(s % FOG_ATLAS_COLUMNS, s / FOG_ATLAS_COLUMNS) * grid;
    float2 texel = origin + clamp(f, 0.5, grid - 0.5);
    return volume.SampleLevel(linear_clamp, texel / atlas, 0);
}

// The integrated volume at screen position `uv` and view depth `depth` (up to the volume's
// distance): light scattered towards the camera (pre-exposed; rgb) and transmittance (a). Each
// froxel holds the integral to its slice's far boundary, so a depth between two boundaries
// interpolates their froxels; before the first boundary it fades in from nothing.
float4 fog_volume_at(float2 uv, float depth)
{
    Texture2D<float4> volume = ResourceDescriptorHeap[frame.fog_lookup.x];
    SamplerState linear_clamp = SamplerDescriptorHeap[frame.fog_lookup.y];
    float2 f = uv * frame.viewport.xy / float(frame.fog_grid.w);
    uint slices = frame.fog_grid.z;
    float s = min(fog_slice_of(depth), float(slices));
    if (s < 1.0)
    {
        return lerp(float4(0.0, 0.0, 0.0, 1.0), fog_volume_slice(volume, linear_clamp, f, 0), s);
    }
    if (s >= float(slices))
    {
        return fog_volume_slice(volume, linear_clamp, f, slices - 1);
    }
    float e = s - 1.0;
    uint lo = min(uint(e), slices - 2);
    float4 a = fog_volume_slice(volume, linear_clamp, f, lo);
    float4 b = fog_volume_slice(volume, linear_clamp, f, lo + 1);
    return lerp(a, b, saturate(e - float(lo)));
}

// The fog between the camera and `distance` metres along `dir` (unit) at screen position `uv`:
// the volume up to its end, then the height fog from there.
float4 fog_along(float3 dir, float distance, float2 uv)
{
    float cos_forward = max(dot(dir, frame.view_forward.xyz), 1e-4);
    float depth = distance * cos_forward;
    float end = frame.fog_params.x;
    float4 near = fog_volume_at(uv, min(depth, end));
    if (depth <= end)
    {
        return near;
    }
    // The far part, seen through the near part.
    float4 far = height_fog_segment(dir, end / cos_forward, distance);
    return float4(far.rgb * near.a + near.rgb, far.a * near.a);
}

// What the atmosphere and the fog between the camera and `world` do to light from there: the
// light they add (pre-exposed; rgb) and their transmittance (a); `color · a + rgb`.
float4 atmosphere_transfer(float3 world)
{
    float4 transfer = float4(0.0, 0.0, 0.0, 1.0);
    if (atmosphere_on())
    {
        float4 ap = aerial_perspective(world);
        transfer = float4(ap.rgb * frame.atmosphere_sun.rgb * frame.sun_direction.w, ap.a);
    }
    // With volumetric fog on, `fog_apply` fogs the scene colour after shading.
    if ((frame.atmosphere.y & ATMO_FOG) != 0 && !fog_volume_on())
    {
        float3 to = world - frame.camera.xyz;
        float distance = length(to);
        float4 fog = height_fog(to / max(distance, 1e-6), distance);
        transfer = float4(transfer.rgb * fog.a + fog.rgb, transfer.a * fog.a);
    }
    return transfer;
}

// Pre-exposed `color` of a surface at `world` behind the atmosphere and the fog.
float3 apply_atmosphere(float3 color, float3 world)
{
    float4 transfer = atmosphere_transfer(world);
    return color * transfer.a + transfer.rgb;
}

// Distance the background is fogged over, in metres.
static const float FOG_SKY_DISTANCE = 100000.0;

// How far the background along `dir` (unit) is fogged: as far as the atmosphere's ground, or
// FOG_SKY_DISTANCE.
float fog_sky_distance(float3 dir)
{
    float distance = FOG_SKY_DISTANCE;
    if (atmosphere_on())
    {
        float ground = atmo_ground_distance(atmo_camera(), dir, atmosphere_model().bottom);
        if (ground >= 0.0)
        {
            distance = min(distance, ground / frame.atmosphere_camera.w);
        }
    }
    return distance;
}

// What is behind everything at a pixel (position in pixels): the background colour, or the sky
// (pre-exposed, with the sun's disc), then the fog.
float3 sky_background(float2 pixel)
{
    float2 ndc = float2(pixel.x * frame.viewport.z * 2.0 - 1.0, 1.0 - pixel.y * frame.viewport.w * 2.0);
    float4 far = mul(frame.inverse_view_projection, float4(ndc, 0.5, 1.0));
    float3 dir = normalize(far.xyz / far.w - frame.camera.xyz);
    float3 color = frame.background.rgb;
    if (atmosphere_on())
    {
        StructuredBuffer<float4> table = ResourceDescriptorHeap[frame.atmosphere.x];
        AtmosphereModel a = atmosphere_model();
        float3 l = sky_view_luminance(table, a, dir) * frame.atmosphere_sun.rgb;
        // The sun's disc: its illuminance over its solid angle, through the atmosphere.
        float cos_radius = frame.atmosphere_sun.w;
        float3 cam = atmo_camera();
        if (cos_radius < 1.0 && dot(dir, frame.sun_direction.xyz) > cos_radius && atmo_ground_distance(cam, dir, a.bottom) < 0.0)
        {
            float r = length(cam);
            float3 t = atmo_transmittance(table, a, r, dot(cam / r, dir));
            l += frame.atmosphere_sun.rgb * t / (2.0 * ATMO_PI * (1.0 - cos_radius));
        }
        // Half floats end at 65,504.
        color = min(l * frame.sun_direction.w, 60000.0);
    }
    // With volumetric fog on, `fog_apply` fogs the scene colour after shading.
    if ((frame.atmosphere.y & ATMO_FOG) != 0 && !fog_volume_on())
    {
        float4 fog = height_fog(dir, fog_sky_distance(dir));
        color = color * fog.a + fog.rgb;
    }
    return color;
}
