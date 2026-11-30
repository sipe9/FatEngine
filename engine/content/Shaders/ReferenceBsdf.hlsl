// Materials and sampling of the GPU reference path tracer: the HLSL twin of `fe_ref`
// (tools/ref/src/bsdf.rs, sampling.rs). The analytic suite and the CPU<->GPU agreement test
// keep the two in step (reference-validation.md, D-024). Local shading frame: normal = +Z,
// both directions point away from the surface.
#pragma once

static const float PI = 3.14159265358979;
static const float INV_PI = 0.318309886183791;
static const float MIN_ROUGHNESS = 0.02;

static const uint MATERIAL_LAMBERT = 0;
static const uint MATERIAL_STANDARD = 1;
static const uint MATERIAL_BLACK = 2;

// ---------------------------------------------------------------------------------------------
// Random numbers: the splitmix64 streams of fe_ref (one per pixel sample).

uint64_t splitmix_mix(uint64_t z)
{
    z = (z ^ (z >> 30)) * 0xBF58476D1CE4E5B9ull;
    z = (z ^ (z >> 27)) * 0x94D049BB133111EBull;
    return z ^ (z >> 31);
}

struct Rng
{
    uint64_t state;

    float next()
    {
        state += 0x9E3779B97F4A7C15ull;
        // 24 random bits: uniform in [0, 1).
        return float(uint(splitmix_mix(state) >> 40)) * (1.0 / 16777216.0);
    }

    float2 next2()
    {
        float a = next();
        return float2(a, next());
    }
};

Rng rng_for_sample(uint64_t seed, uint64_t pixel, uint64_t sample_index)
{
    Rng rng;
    rng.state = splitmix_mix(seed ^ 0x5851F42D4C957F2Dull)
        ^ splitmix_mix(pixel * 0x9E3779B97F4A7C15ull)
        ^ splitmix_mix(sample_index * 0xD1B54A32D192ED03ull + 1);
    return rng;
}

// ---------------------------------------------------------------------------------------------
// Frames and warps.

struct Frame
{
    float3 t;
    float3 b;
    float3 n;

    float3 to_local(float3 v) { return float3(dot(v, t), dot(v, b), dot(v, n)); }
    float3 to_world(float3 v) { return t * v.x + b * v.y + n * v.z; }
};

// Duff et al. 2017.
Frame make_frame(float3 n)
{
    float s = n.z >= 0.0 ? 1.0 : -1.0;
    float a = -1.0 / (s + n.z);
    float b = n.x * n.y * a;
    Frame f;
    f.t = float3(1.0 + s * n.x * n.x * a, s * b, -s * n.x);
    f.b = float3(b, s + n.y * n.y * a, -n.y);
    f.n = n;
    return f;
}

float3 cosine_hemisphere(float2 u)
{
    float r = sqrt(u.x);
    float phi = 2.0 * PI * u.y;
    return float3(r * cos(phi), r * sin(phi), sqrt(max(0.0, 1.0 - u.x)));
}

float cosine_hemisphere_pdf(float cos_theta)
{
    return max(cos_theta, 0.0) * INV_PI;
}

// Barycentrics (b1, b2) uniform over a triangle.
float2 uniform_triangle(float2 u)
{
    float su = sqrt(u.x);
    return float2(u.y * su, 1.0 - su);
}

float power_heuristic(float a, float b)
{
    float a2 = a * a;
    float b2 = b * b;
    return a2 + b2 == 0.0 ? 0.0 : a2 / (a2 + b2);
}

float luminance(float3 c)
{
    return dot(c, float3(0.2126, 0.7152, 0.0722));
}

// ---------------------------------------------------------------------------------------------
// The standard material: GGX, height-correlated Smith, Schlick (F0 0.04 for dielectrics),
// Lambert diffuse weighted by 1 - F; VNDF sampling (Heitz 2018).

float3 schlick(float3 f0, float c)
{
    float m = saturate(1.0 - c);
    float m2 = m * m;
    return f0 + (1.0 - f0) * (m2 * m2 * m);
}

float ggx_d(float n_dot_h, float a2)
{
    float d = n_dot_h * n_dot_h * (a2 - 1.0) + 1.0;
    return a2 / (PI * d * d);
}

float smith_v(float n_dot_v, float n_dot_l, float a2)
{
    float gv = n_dot_l * sqrt(n_dot_v * n_dot_v * (1.0 - a2) + a2);
    float gl = n_dot_v * sqrt(n_dot_l * n_dot_l * (1.0 - a2) + a2);
    return 0.5 / (gv + gl);
}

float smith_g1(float n_dot_v, float a2)
{
    return 2.0 * n_dot_v / (n_dot_v + sqrt(a2 + (1.0 - a2) * n_dot_v * n_dot_v));
}

float3 sample_vndf(float3 wo, float alpha, float2 u)
{
    float3 vh = normalize(float3(alpha * wo.x, alpha * wo.y, wo.z));
    float len2 = vh.x * vh.x + vh.y * vh.y;
    float3 t1 = len2 > 0.0 ? float3(-vh.y, vh.x, 0.0) / sqrt(len2) : float3(1.0, 0.0, 0.0);
    float3 t2 = cross(vh, t1);
    float r = sqrt(u.x);
    float phi = 2.0 * PI * u.y;
    float p1 = r * cos(phi);
    float s = 0.5 * (1.0 + vh.z);
    float p2 = (1.0 - s) * sqrt(max(0.0, 1.0 - p1 * p1)) + s * r * sin(phi);
    float3 nh = t1 * p1 + t2 * p2 + vh * sqrt(max(0.0, 1.0 - p1 * p1 - p2 * p2));
    return normalize(float3(alpha * nh.x, alpha * nh.y, max(0.0, nh.z)));
}

struct Bsdf
{
    uint kind;
    float3 diffuse; // Lambert: albedo
    float3 f0;
    float a2;
    float alpha;

    float specular_probability(float3 wo)
    {
        float spec = luminance(schlick(f0, wo.z));
        float diff = luminance(diffuse) * (1.0 - spec);
        if (diff <= 0.0)
            return 1.0;
        if (spec <= 0.0)
            return 0.0;
        return clamp(spec / (spec + diff), 0.1, 0.9);
    }

    float3 eval(float3 wo, float3 wi)
    {
        if (wo.z <= 0.0 || wi.z <= 0.0 || kind == MATERIAL_BLACK)
            return 0.0;
        if (kind == MATERIAL_LAMBERT)
            return diffuse * INV_PI;
        float3 h = normalize(wo + wi);
        float3 f = schlick(f0, dot(wo, h));
        return f * (ggx_d(h.z, a2) * smith_v(wo.z, wi.z, a2)) + (1.0 - f) * diffuse * INV_PI;
    }

    float pdf(float3 wo, float3 wi)
    {
        if (wo.z <= 0.0 || wi.z <= 0.0 || kind == MATERIAL_BLACK)
            return 0.0;
        if (kind == MATERIAL_LAMBERT)
            return cosine_hemisphere_pdf(wi.z);
        float3 h = normalize(wo + wi);
        float p = specular_probability(wo);
        float spec = smith_g1(wo.z, a2) * ggx_d(h.z, a2) / (4.0 * wo.z);
        return p * spec + (1.0 - p) * cosine_hemisphere_pdf(wi.z);
    }

    // Returns false if no direction was produced; otherwise wi, f and pdf.
    bool sample(float3 wo, float3 u, out float3 wi, out float3 f, out float sample_pdf)
    {
        wi = 0.0;
        f = 0.0;
        sample_pdf = 0.0;
        if (wo.z <= 0.0 || kind == MATERIAL_BLACK)
            return false;
        if (kind == MATERIAL_STANDARD && u.x < specular_probability(wo))
        {
            float3 h = sample_vndf(wo, alpha, u.yz);
            wi = 2.0 * dot(wo, h) * h - wo;
        }
        else
        {
            wi = cosine_hemisphere(u.yz);
        }
        sample_pdf = pdf(wo, wi);
        if (wi.z <= 0.0 || sample_pdf <= 0.0)
            return false;
        f = eval(wo, wi);
        return true;
    }
};

Bsdf make_bsdf(uint kind, float3 base_color, float metallic, float roughness)
{
    Bsdf b;
    b.kind = kind;
    b.diffuse = base_color;
    b.f0 = 0.0;
    b.alpha = 1.0;
    b.a2 = 1.0;
    if (kind == MATERIAL_STANDARD)
    {
        float m = saturate(metallic);
        b.alpha = pow(clamp(roughness, MIN_ROUGHNESS, 1.0), 2.0);
        b.a2 = b.alpha * b.alpha;
        b.diffuse = base_color * (1.0 - m);
        b.f0 = lerp(float3(0.04, 0.04, 0.04), base_color, m);
    }
    return b;
}
