cbuffer ConvertParams : register(b0) {
    float4 uv_rect;    // (u0, v0, du, dv) normalized visible crop inside coded texture
    float4 y_clamp;    // (min_u, min_v, max_u, max_v) visible luma texel-center bounds
    float4 uv_clamp;   // (min_u, min_v, max_u, max_v) visible chroma texel-center bounds
    float4 row_r;      // (r_y, r_u, r_v, r_bias)
    float4 row_g;      // (g_y, g_u, g_v, g_bias)
    float4 row_b;      // (b_y, b_u, b_v, b_bias)
    float4 slice_info; // (array_slice, chroma_shift_x, 0, 0)
};

struct VsOut {
    float4 pos : SV_Position;
    float2 uv  : TEXCOORD0;
};

VsOut vs_main(uint id : SV_VertexID) {
    VsOut o;
    float2 quad = float2((id == 1) ? 2.0 : 0.0, (id == 2) ? 2.0 : 0.0);
    o.pos = float4(quad.x * 2.0 - 1.0, 1.0 - quad.y * 2.0, 0.0, 1.0);
    o.uv = uv_rect.xy + quad * uv_rect.zw;
    return o;
}

SamplerState linear_clamp : register(s0);

Texture2D<float> tex_y_2d : register(t0);
Texture2D<float2> tex_uv_2d : register(t1);

Texture2DArray<float> tex_y_arr : register(t0);
Texture2DArray<float2> tex_uv_arr : register(t1);

float4 yuv_to_rgb(float y, float2 uv) {
    float4 yuv1 = float4(y, uv.x, uv.y, 1.0);
    float r = saturate(dot(row_r, yuv1));
    float g = saturate(dot(row_g, yuv1));
    float b = saturate(dot(row_b, yuv1));
    return float4(r, g, b, 1.0);
}

float4 ps_main_2d(VsOut i) : SV_Target {
    float2 y_uv = clamp(i.uv, y_clamp.xy, y_clamp.zw);
    float2 c_uv = clamp(float2(i.uv.x + slice_info.y, i.uv.y), uv_clamp.xy, uv_clamp.zw);
    float y = tex_y_2d.Sample(linear_clamp, y_uv);
    float2 uv = tex_uv_2d.Sample(linear_clamp, c_uv);
    return yuv_to_rgb(y, uv);
}

float4 ps_main_array(VsOut i) : SV_Target {
    float2 y_uv = clamp(i.uv, y_clamp.xy, y_clamp.zw);
    float2 c_uv = clamp(float2(i.uv.x + slice_info.y, i.uv.y), uv_clamp.xy, uv_clamp.zw);
    float y = tex_y_arr.Sample(linear_clamp, float3(y_uv, slice_info.x));
    float2 uv = tex_uv_arr.Sample(linear_clamp, float3(c_uv, slice_info.x));
    return yuv_to_rgb(y, uv);
}
