// BGRA8 -> NV12 conversion.
//
// Doing this ourselves rather than letting NVENC ingest ARGB is what keeps
// colours correct: the encoder's built-in conversion picks a matrix and range
// we cannot control, which is the usual cause of washed-out or over-saturated
// clips. Every coefficient here comes from the constant buffer, so BT.709 vs
// BT.601 and limited vs full range are runtime settings.
//
// Each thread handles one 2x2 pixel block: four luma samples and, because the
// colour transform is linear, one chroma sample taken from the averaged RGB of
// the block (identical to averaging the chroma, at a quarter of the work).

Texture2D<float4> Source : register(t0);
RWTexture2D<float> LumaOut : register(u0);
RWTexture2D<float2> ChromaOut : register(u1);

cbuffer Params : register(b0)
{
    uint2 LumaSize;      // luma plane dimensions, always even
    uint2 SourceSize;    // captured texture dimensions
    float4 LumaCoef;     // rgb = Kr, Kg, Kb; w = luma offset (16/255 or 0)
    float4 ChromaCoef;   // x = 1/(2*(1-Kb)), y = 1/(2*(1-Kr)), z = chroma scale, w = chroma offset
    float4 Scale;        // x = luma scale (219/255 or 1); yzw unused
};

float3 LoadPixel(uint2 pos)
{
    float2 src = (float2(pos) + 0.5) * float2(SourceSize) / float2(LumaSize) - 0.5;
    src = clamp(src, 0.0, float2(SourceSize) - 1.0);
    uint2 p0 = (uint2)floor(src);
    uint2 p1 = min(p0 + 1, SourceSize - 1);
    float2 f = src - float2(p0);
    float3 top = lerp(Source[p0].rgb, Source[uint2(p1.x, p0.y)].rgb, f.x);
    float3 bot = lerp(Source[uint2(p0.x, p1.y)].rgb, Source[p1].rgb, f.x);
    return lerp(top, bot, f.y);
}

float RgbToLuma(float3 rgb)
{
    return dot(rgb, LumaCoef.rgb);
}

[numthreads(8, 8, 1)]
void main(uint3 id : SV_DispatchThreadID)
{
    uint2 base = id.xy * 2;
    if (base.x >= LumaSize.x || base.y >= LumaSize.y)
    {
        return;
    }

    float3 tl = LoadPixel(base + uint2(0, 0));
    float3 tr = LoadPixel(base + uint2(1, 0));
    float3 bl = LoadPixel(base + uint2(0, 1));
    float3 br = LoadPixel(base + uint2(1, 1));

    float lumaScale = Scale.x;
    float lumaOffset = LumaCoef.w;

    LumaOut[base + uint2(0, 0)] = RgbToLuma(tl) * lumaScale + lumaOffset;
    LumaOut[base + uint2(1, 0)] = RgbToLuma(tr) * lumaScale + lumaOffset;
    LumaOut[base + uint2(0, 1)] = RgbToLuma(bl) * lumaScale + lumaOffset;
    LumaOut[base + uint2(1, 1)] = RgbToLuma(br) * lumaScale + lumaOffset;

    float3 avg = (tl + tr + bl + br) * 0.25;
    float y = RgbToLuma(avg);

    float u = (avg.b - y) * ChromaCoef.x;
    float v = (avg.r - y) * ChromaCoef.y;

    float2 chroma = float2(u, v) * ChromaCoef.z + ChromaCoef.w;
    ChromaOut[id.xy] = saturate(chroma);
}
