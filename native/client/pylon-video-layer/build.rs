// Precompiles the Tier 3 NV12 -> BGRA HLSL shaders into DXBC bytecode at build time on Windows
// so the runtime never loads or depends on d3dcompiler_47.dll.

fn main() {
    println!("cargo:rerun-if-changed=src/nv12_to_bgra.hlsl");
    #[cfg(target_os = "windows")]
    compile_shaders();
}

#[cfg(target_os = "windows")]
fn compile_shaders() {
    use std::{env, fs, path::PathBuf, ptr};
    use windows::{
        Win32::Graphics::Direct3D::{
            Fxc::{D3DCOMPILE_OPTIMIZATION_LEVEL3, D3DCompile},
            ID3DBlob,
        },
        core::PCSTR,
    };

    let source = include_bytes!("src/nv12_to_bgra.hlsl");
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR"));

    let targets = [
        (c"vs_main", c"vs_4_0", "nv12_vs.dxbc"),
        (c"ps_main_2d", c"ps_4_0", "nv12_ps_2d.dxbc"),
        (c"ps_main_array", c"ps_4_0", "nv12_ps_array.dxbc"),
    ];

    for (entry, profile, filename) in targets {
        let mut code: Option<ID3DBlob> = None;
        let mut errors: Option<ID3DBlob> = None;
        // SAFETY: source bytes and NUL-terminated ASCII entry/profile names live through the call.
        let res = unsafe {
            D3DCompile(
                source.as_ptr().cast(),
                source.len(),
                PCSTR(c"nv12_to_bgra.hlsl".as_ptr().cast()),
                None,
                None,
                PCSTR(entry.as_ptr().cast()),
                PCSTR(profile.as_ptr().cast()),
                D3DCOMPILE_OPTIMIZATION_LEVEL3,
                0,
                &mut code,
                Some(&mut errors),
            )
        };
        if let Err(err) = res {
            let msg = errors
                .as_ref()
                .map(|blob| unsafe {
                    let slice = std::slice::from_raw_parts(
                        blob.GetBufferPointer().cast::<u8>(),
                        blob.GetBufferSize(),
                    );
                    String::from_utf8_lossy(slice).into_owned()
                })
                .unwrap_or_default();
            panic!("D3DCompile failed for {entry:?}: {err}\n{msg}");
        }
        let blob = code.expect("D3DCompile produced no bytecode");
        // SAFETY: blob buffer pointer and length are valid while `blob` is alive.
        let bytes = unsafe {
            let p = blob.GetBufferPointer();
            assert_ne!(p, ptr::null_mut());
            std::slice::from_raw_parts(p.cast::<u8>(), blob.GetBufferSize())
        };
        fs::write(out_dir.join(filename), bytes)
            .unwrap_or_else(|e| panic!("failed to write {filename}: {e}"));
    }
}
