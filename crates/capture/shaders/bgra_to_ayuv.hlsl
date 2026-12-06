// BGRA8 -> AYUV (4:4:4) conversion.
//
// The 4:2:0 path stores colour at a quarter of the resolution, which is what
// softens text, thin lines and hard colour edges however low the quantiser
// goes. This keeps a full chroma sample per pixel, so those survive.
//
// AYUV is a single packed plane: one 32-bit word per pixel holding V, U, Y and
// A from the low byte upwards. That means one thread per pixel and one write,
// rather than the 2x2 block the subsampled path needs.

Texture2D<float4> Source : register(t0);
RWTexture2D<float4> Output : register(u0);

cbuffer Params : register(b0)
{
    uint2 OutputSize;    // picture dimensions
    uint2 SourceSize;    // captured texture dimensions
    float4 LumaCoef;     // rgb = Kr, Kg, Kb; w = luma offset (16/255 or 0)
    float4 ChromaCoef;   // x = 1/(2*(1-Kb)), y = 1/(2*(1-Kr)), z = chroma scale, w = chroma offset
    float4 Scale;        // x = luma scale (219/255 or 1); yzw unused
};

[numthreads(8, 8, 1)]
void main(uint3 id : SV_DispatchThreadID)
{
    if (id.x >= OutputSize.x || id.y >= OutputSize.y)
    {
        return;
    }

    float2 src = (float2(id.xy) + 0.5) * float2(SourceSize) / float2(OutputSize) - 0.5;
    src = clamp(src, 0.0, float2(SourceSize) - 1.0);
    uint2 p0 = (uint2)floor(src);
    uint2 p1 = min(p0 + 1, SourceSize - 1);
    float2 f = src - float2(p0);
    float3 top = lerp(Source[p0].rgb, Source[uint2(p1.x, p0.y)].rgb, f.x);
    float3 bot = lerp(Source[uint2(p0.x, p1.y)].rgb, Source[p1].rgb, f.x);
    float3 rgb = lerp(top, bot, f.y);

    float y = dot(rgb, LumaCoef.rgb);
    float u = (rgb.b - y) * ChromaCoef.x;
    float v = (rgb.r - y) * ChromaCoef.y;

    float luma = y * Scale.x + LumaCoef.w;
    float2 chroma = saturate(float2(u, v) * ChromaCoef.z + ChromaCoef.w);

    // The view is RGBA8 over an AYUV surface, so the channels line up as
    // V, U, Y, A from the low byte. Alpha is unused by the encoder but has to
    // be written, or the surface keeps whatever was there before.
    Output[id.xy] = float4(chroma.y, chroma.x, luma, 1.0);
}
