// The atmosphere's lookup tables (M6.7; fe_render::atmosphere, Hillaire 2020), written into the
// table buffer (`atmosphere_params.luts`, a RWStructuredBuffer<float4>) by compute passes of the
// scene library: transmittance and multiple scattering when the atmosphere changes (`sky-luts`);
// the sky view, the aerial perspective volume, the prefiltered environment and the irradiance
// every frame (`sky`). Each pass reads what an earlier one wrote through the same view. Needs
// `atmosphere_params` (AtmosphereParams), `frame` and Atmosphere.hlsli.
#pragma once

struct AtmoScattering
{
    float3 l;
    float3 f_ms;
};

// Scattered luminance along `d` from `p` (planet frame, km) to the ground or the top of the
// atmosphere, for a sun of 1 lux towards `sun`, in `steps` midpoint steps; the ground's
// reflection where the ray meets it. `ms_pass`: isotropic phase, no multiple scattering (the
// multiple scattering table's own integral, with f_ms); otherwise Rayleigh and Mie phases plus
// the multiple scattering table.
template<typename B>
AtmoScattering atmo_integrate(B luts, AtmosphereModel a, float3 p, float3 d, float3 sun, uint steps, bool ms_pass)
{
    AtmoScattering result;
    result.l = 0.0;
    result.f_ms = 0.0;
    float t_ground = atmo_ground_distance(p, d, a.bottom);
    float t_max = t_ground >= 0.0 ? t_ground : atmo_top_distance(p, d, a.top);
    // (On the ground, a downward ray meets it at once: no air, but the ground's light.)
    if (t_max <= 0.0 && t_ground < 0.0)
    {
        return result;
    }
    float c = dot(d, sun);
    float phase_r = rayleigh_phase(c);
    float phase_m = mie_phase(a.mie_g, c);
    float dt = t_max / float(steps);
    float3 throughput = 1.0;
    for (uint i = 0; i < steps; i++)
    {
        float3 q = p + d * ((float(i) + 0.5) * dt);
        float r = length(q);
        float3 up = q / r;
        float mu_s = dot(up, sun);
        AtmosphereMedium m = atmosphere_medium(a, r - a.bottom);
        float3 sun_t = atmo_ground_distance(q, sun, a.bottom) >= 0.0 ? 0.0 : atmo_transmittance(luts, a, r, mu_s);
        float3 scattering = m.rayleigh + m.mie;
        float3 s;
        if (ms_pass)
        {
            s = sun_t * scattering / (4.0 * ATMO_PI);
        }
        else
        {
            s = sun_t * (m.rayleigh * phase_r + m.mie * phase_m)
                + atmo_multiscatter(luts, a, r, mu_s) * scattering;
        }
        float3 sample_t = exp(-m.extinction * dt);
        float3 integral = (1.0 - sample_t) / max(m.extinction, 1e-12);
        result.l += throughput * s * integral;
        result.f_ms += throughput * scattering * integral;
        throughput *= sample_t;
    }
    if (t_ground >= 0.0)
    {
        float3 q = p + d * t_ground;
        float3 up = normalize(q);
        float mu_s = dot(up, sun);
        float3 sun_t = atmo_transmittance(luts, a, a.bottom, mu_s);
        result.l += throughput * sun_t * saturate(mu_s) * a.albedo / ATMO_PI;
    }
    return result;
}

// Transmittance to the top of the atmosphere over (r, μ): 40 steps.
[numthreads(8, 8, 1)]
void atmosphere_transmittance(uint3 id : SV_DispatchThreadID)
{
    if (any(id.xy >= ATMO_TRANSMITTANCE_SIZE))
    {
        return;
    }
    RWStructuredBuffer<float4> luts = ResourceDescriptorHeap[atmosphere_params.luts];
    AtmosphereModel a = atmosphere_model();
    float r;
    float mu;
    transmittance_r_mu(a, float2(id.xy) / float2(ATMO_TRANSMITTANCE_SIZE - 1), r, mu);
    float3 p = float3(0.0, r, 0.0);
    float3 d = float3(sqrt(max(1.0 - mu * mu, 0.0)), mu, 0.0);
    float t_max = atmo_top_distance(p, d, a.top);
    float dt = t_max / 40.0;
    float3 depth = 0.0;
    for (uint i = 0; i < 40; i++)
    {
        float3 q = p + d * ((float(i) + 0.5) * dt);
        depth += atmosphere_medium(a, length(q) - a.bottom).extinction * dt;
    }
    luts[ATMO_TRANSMITTANCE_BASE + id.y * ATMO_TRANSMITTANCE_SIZE.x + id.x] = float4(exp(-depth), 1.0);
}

groupshared float3 gs_ms_l[64];
groupshared float3 gs_ms_f[64];

// Multiple scattering (Ψ_ms, Hillaire 2020 §5.5) over (μ_s, altitude): one group per entry, a
// thread per direction (8 × 8 over the sphere, as fe_render::atmosphere's reference).
[numthreads(64, 1, 1)]
void atmosphere_multiscatter(uint3 group : SV_GroupID, uint thread : SV_GroupIndex)
{
    RWStructuredBuffer<float4> luts = ResourceDescriptorHeap[atmosphere_params.luts];
    AtmosphereModel a = atmosphere_model();
    float2 unit = float2(group.xy) / float2(ATMO_MULTISCATTER_SIZE - 1);
    float mu_s = unit.x * 2.0 - 1.0;
    float r = clamp(a.bottom + unit.y * (a.top - a.bottom), a.bottom + 1e-4, a.top - 1e-4);
    float3 p = float3(0.0, r, 0.0);
    float3 sun = float3(sqrt(max(1.0 - mu_s * mu_s, 0.0)), mu_s, 0.0);
    float u = (float(thread % 8) + 0.5) / 8.0;
    float v = (float(thread / 8) + 0.5) / 8.0;
    float cos_theta = 1.0 - 2.0 * v;
    float sin_theta = sqrt(max(1.0 - cos_theta * cos_theta, 0.0));
    float phi = 2.0 * ATMO_PI * u;
    float3 d = float3(sin_theta * cos(phi), cos_theta, sin_theta * sin(phi));
    AtmoScattering s = atmo_integrate(luts, a, p, d, sun, 20, true);
    gs_ms_l[thread] = s.l;
    gs_ms_f[thread] = s.f_ms;
    GroupMemoryBarrierWithGroupSync();
    for (uint stride = 32; stride > 0; stride >>= 1)
    {
        if (thread < stride)
        {
            gs_ms_l[thread] += gs_ms_l[thread + stride];
            gs_ms_f[thread] += gs_ms_f[thread + stride];
        }
        GroupMemoryBarrierWithGroupSync();
    }
    if (thread == 0)
    {
        // Averages over the sphere; the series of further orders sums to 1 / (1 - f_ms).
        float3 l2 = gs_ms_l[0] / 64.0;
        float3 f = gs_ms_f[0] / 64.0;
        luts[ATMO_MULTISCATTER_BASE + group.y * ATMO_MULTISCATTER_SIZE.x + group.x] = float4(l2 / (1.0 - f), 1.0);
    }
}

// The sky around the camera: 32 steps per texel, in a frame with the sun at zero azimuth.
[numthreads(8, 8, 1)]
void atmosphere_sky_view(uint3 id : SV_DispatchThreadID)
{
    if (any(id.xy >= ATMO_SKY_VIEW_SIZE))
    {
        return;
    }
    RWStructuredBuffer<float4> luts = ResourceDescriptorHeap[atmosphere_params.luts];
    AtmosphereModel a = atmosphere_model();
    float3 cam = atmo_camera();
    float r = length(cam);
    float mu_s = dot(cam / r, frame.sun_direction.xyz);
    float view_zenith_cos;
    float light_view_cos;
    sky_view_angles(a, r, float2(id.xy) / float2(ATMO_SKY_VIEW_SIZE - 1), view_zenith_cos, light_view_cos);
    float view_zenith_sin = sqrt(max(1.0 - view_zenith_cos * view_zenith_cos, 0.0));
    float3 d = float3(
        view_zenith_sin * light_view_cos,
        view_zenith_cos,
        view_zenith_sin * sqrt(max(1.0 - light_view_cos * light_view_cos, 0.0)));
    float3 sun = float3(sqrt(max(1.0 - mu_s * mu_s, 0.0)), mu_s, 0.0);
    AtmoScattering s = atmo_integrate(luts, a, float3(0.0, r, 0.0), d, sun, 32, false);
    luts[ATMO_SKY_VIEW_BASE + id.y * ATMO_SKY_VIEW_SIZE.x + id.x] = float4(s.l, 1.0);
}

// Aerial perspective: a thread per screen column (froxel centres), marching its ray through the
// depth slices (quadratic in depth, 2 steps each), storing each slice's integral so far.
[numthreads(8, 8, 1)]
void atmosphere_aerial(uint3 id : SV_DispatchThreadID)
{
    if (any(id.xy >= ATMO_AERIAL_SIZE.xy))
    {
        return;
    }
    RWStructuredBuffer<float4> luts = ResourceDescriptorHeap[atmosphere_params.luts];
    AtmosphereModel a = atmosphere_model();
    float2 uv = (float2(id.xy) + 0.5) / float2(ATMO_AERIAL_SIZE.xy);
    float2 ndc = float2(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0);
    float4 far = mul(frame.inverse_view_projection, float4(ndc, 0.5, 1.0));
    float3 d = normalize(far.xyz / far.w - frame.camera.xyz);
    float3 p = atmo_camera();
    float3 sun = frame.sun_direction.xyz;
    float c = dot(d, sun);
    float phase_r = rayleigh_phase(c);
    float phase_m = mie_phase(a.mie_g, c);
    float3 l = 0.0;
    float3 throughput = 1.0;
    float t = 0.0;
    uint slice_size = ATMO_AERIAL_SIZE.x * ATMO_AERIAL_SIZE.y;
    for (uint slice = 0; slice < ATMO_AERIAL_SIZE.z; slice++)
    {
        float s = float(slice + 1) / float(ATMO_AERIAL_SIZE.z);
        float t_end = ATMO_AERIAL_KM * s * s;
        float dt = (t_end - t) * 0.5;
        for (uint k = 0; k < 2; k++)
        {
            float3 q = p + d * (t + (float(k) + 0.5) * dt);
            float r = max(length(q), a.bottom);
            float3 up = q / length(q);
            float mu_s = dot(up, sun);
            AtmosphereMedium m = atmosphere_medium(a, r - a.bottom);
            float3 sun_t = atmo_ground_distance(up * r, sun, a.bottom) >= 0.0 ? 0.0 : atmo_transmittance(luts, a, r, mu_s);
            float3 scattering = m.rayleigh + m.mie;
            float3 src = sun_t * (m.rayleigh * phase_r + m.mie * phase_m)
                + atmo_multiscatter(luts, a, r, mu_s) * scattering;
            float3 sample_t = exp(-m.extinction * dt);
            l += throughput * src * (1.0 - sample_t) / max(m.extinction, 1e-12);
            throughput *= sample_t;
        }
        t = t_end;
        luts[ATMO_AERIAL_BASE + slice * slice_size + id.y * ATMO_AERIAL_SIZE.x + id.x] =
            float4(l, dot(throughput, 1.0 / 3.0));
    }
}

// Radical inverse in base 2 (Hammersley points).
float atmo_radical_inverse(uint i)
{
    return float(reversebits(i)) * 2.3283064365386963e-10;
}

// The prefiltered environment: level 0 the sky view in latitude-longitude, level k the sky
// convolved with a GGX lobe of perceptual roughness k / (levels - 1) (N = V = R, 64 samples).
[numthreads(8, 8, 1)]
void atmosphere_environment(uint3 id : SV_DispatchThreadID)
{
    uint level = id.z;
    uint2 size = uint2(ATMO_ENVIRONMENT_SIZE.x >> level, ATMO_ENVIRONMENT_SIZE.y >> level);
    if (level >= ATMO_ENVIRONMENT_LEVELS || any(id.xy >= size))
    {
        return;
    }
    RWStructuredBuffer<float4> luts = ResourceDescriptorHeap[atmosphere_params.luts];
    AtmosphereModel a = atmosphere_model();
    float3 n = environment_direction((float2(id.xy) + 0.5) / float2(size));
    float3 l = 0.0;
    if (level == 0)
    {
        l = sky_view_luminance(luts, a, n);
    }
    else
    {
        float roughness = float(level) / float(ATMO_ENVIRONMENT_LEVELS - 1);
        float alpha = roughness * roughness;
        float3 helper = abs(n.y) < 0.999 ? float3(0.0, 1.0, 0.0) : float3(1.0, 0.0, 0.0);
        float3 tx = normalize(cross(helper, n));
        float3 ty = cross(n, tx);
        float weight = 0.0;
        for (uint i = 0; i < 64; i++)
        {
            float2 xi = float2((float(i) + 0.5) / 64.0, atmo_radical_inverse(i));
            float phi = 2.0 * ATMO_PI * xi.x;
            float cos_theta = sqrt((1.0 - xi.y) / (1.0 + (alpha * alpha - 1.0) * xi.y));
            float sin_theta = sqrt(max(1.0 - cos_theta * cos_theta, 0.0));
            float3 h = tx * (sin_theta * cos(phi)) + ty * (sin_theta * sin(phi)) + n * cos_theta;
            float3 dir = 2.0 * dot(n, h) * h - n;
            float n_dot_l = dot(n, dir);
            if (n_dot_l > 0.0)
            {
                l += sky_view_luminance(luts, a, dir) * n_dot_l;
                weight += n_dot_l;
            }
        }
        l /= max(weight, 1e-6);
    }
    luts[environment_level_base(level) + id.y * size.x + id.x] = float4(l, 1.0);
}

groupshared float3 gs_sh[256][9];

// The sky's irradiance as spherical harmonics: level 0 of the environment projected (each
// texel's solid angle), convolved with the cosine lobe (π, 2π/3, π/4 per band).
[numthreads(256, 1, 1)]
void atmosphere_irradiance(uint thread : SV_GroupIndex)
{
    RWStructuredBuffer<float4> luts = ResourceDescriptorHeap[atmosphere_params.luts];
    float3 c[9];
    [unroll]
    for (uint j = 0; j < 9; j++)
    {
        c[j] = 0.0;
    }
    uint2 size = ATMO_ENVIRONMENT_SIZE;
    for (uint i = thread; i < size.x * size.y; i += 256)
    {
        uint2 xy = uint2(i % size.x, i / size.x);
        float2 uv = (float2(xy) + 0.5) / float2(size);
        float3 d = environment_direction(uv);
        float solid_angle = (2.0 * ATMO_PI / float(size.x)) * (ATMO_PI / float(size.y)) * sin(ATMO_PI * uv.y);
        float3 l = luts[ATMO_ENVIRONMENT_BASE + i].rgb * solid_angle;
        float b[9];
        sh9_basis(d, b);
        [unroll]
        for (uint k = 0; k < 9; k++)
        {
            c[k] += l * b[k];
        }
    }
    [unroll]
    for (uint k = 0; k < 9; k++)
    {
        gs_sh[thread][k] = c[k];
    }
    GroupMemoryBarrierWithGroupSync();
    for (uint stride = 128; stride > 0; stride >>= 1)
    {
        if (thread < stride)
        {
            [unroll]
            for (uint k = 0; k < 9; k++)
            {
                gs_sh[thread][k] += gs_sh[thread + stride][k];
            }
        }
        GroupMemoryBarrierWithGroupSync();
    }
    if (thread < 9)
    {
        float band = thread == 0 ? ATMO_PI : (thread < 4 ? 2.0 * ATMO_PI / 3.0 : ATMO_PI / 4.0);
        luts[ATMO_IRRADIANCE_BASE + thread] = float4(gs_sh[0][thread] * band, 1.0);
    }
}
