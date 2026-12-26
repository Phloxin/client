// Embeds `build/icon.ico` as Windows icon resource ID 1 in `pylon-client.exe` so Explorer, the
// taskbar, Alt+Tab, and GPUI's `LoadImageW(module, PCWSTR(1), ...)` display the Pylon icon.
//
// Writing a raw 32-bit `.res` file directly avoids external tool discovery (`rc.exe`) and keeps
// zero build dependencies. On MSVC, `link.exe` passes every raw `.res` input (including
// `gpui_platform_windows`'s manifest resource, which uses type `RT_MANIFEST` = 24) to a single
// `cvtres` invocation, so `RT_ICON` (3) and `RT_GROUP_ICON` (14) merge cleanly without conflict.

use std::{
    env, fs,
    path::{Path, PathBuf},
};

const HEADER_SIZE: u32 = 32;
const RT_ICON: u16 = 3;
const RT_GROUP_ICON: u16 = 14;
const GROUP_ICON_ID: u16 = 1;
const LANG_EN_US: u16 = 0x0409;
const MEM_ICON: u16 = 0x1010; // MOVEABLE | DISCARDABLE
const MEM_GROUP_ICON: u16 = 0x1030; // MOVEABLE | PURE | DISCARDABLE

fn main() {
    println!("cargo::rerun-if-changed=build.rs");

    let manifest_dir =
        PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    emit_expected_cef_version(&manifest_dir);

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let icon_path = manifest_dir.join("../../../build/icon.ico");
    println!("cargo::rerun-if-changed={}", icon_path.display());

    match env::var("CARGO_CFG_TARGET_ENV").as_deref() {
        Ok("msvc") => embed_icon_msvc(&icon_path),
        Ok(other) => {
            println!("cargo::warning=skipping Windows icon embedding for target env {other}");
        }
        Err(_) => {}
    }
}

fn emit_expected_cef_version(manifest_dir: &Path) {
    let lock_path = manifest_dir.join("../../web/Cargo.lock");
    println!("cargo::rerun-if-changed={}", lock_path.display());
    let contents = fs::read_to_string(&lock_path)
        .unwrap_or_else(|err| panic!("failed to read {}: {err}", lock_path.display()));
    let version = parse_cef_version(&contents)
        .unwrap_or_else(|err| panic!("invalid {}: {err}", lock_path.display()));
    println!("cargo::rustc-env=PYLON_EXPECTED_CEF_VERSION={version}");
}

fn parse_cef_version(lock_contents: &str) -> Result<String, String> {
    let mut in_package = false;
    let mut in_cef_dll_sys = false;
    for raw_line in lock_contents.lines() {
        let line = raw_line.trim();
        if line == "[[package]]" {
            in_package = true;
            in_cef_dll_sys = false;
            continue;
        }
        if !in_package {
            continue;
        }
        if line == r#"name = "cef-dll-sys""# {
            in_cef_dll_sys = true;
            continue;
        }
        if in_cef_dll_sys && let Some(rest) = line.strip_prefix("version = ") {
            let full = rest.trim_matches('"');
            let cef_version = full
                .split_once('+')
                .map(|(_, meta)| meta)
                .ok_or_else(|| format!("cef-dll-sys version lacks '+<cef_version>': {full}"))?;
            if cef_version.is_empty()
                || cef_version == "."
                || cef_version == ".."
                || cef_version.contains(['/', '\\', '\0'])
            {
                return Err(format!(
                    "cef-dll-sys CEF version is not a valid path segment: {cef_version:?}"
                ));
            }
            return Ok(cef_version.to_owned());
        }
    }
    Err("missing cef-dll-sys package entry".into())
}

fn embed_icon_msvc(icon_path: &Path) {
    let ico = fs::read(icon_path)
        .unwrap_or_else(|err| panic!("failed to read {}: {err}", icon_path.display()));
    let res = build_icon_res(&ico)
        .unwrap_or_else(|err| panic!("invalid icon file {}: {err}", icon_path.display()));

    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("OUT_DIR"));
    let out_path = out_dir.join("pylon-icon.res");
    fs::write(&out_path, res)
        .unwrap_or_else(|err| panic!("failed to write {}: {err}", out_path.display()));

    println!(
        "cargo::rustc-link-arg-bin=pylon-client={}",
        out_path.display()
    );
}

fn build_icon_res(ico: &[u8]) -> Result<Vec<u8>, String> {
    if ico.len() < 6 {
        return Err("file shorter than ICONDIR header".into());
    }
    let reserved = read_u16(ico, 0)?;
    let icon_type = read_u16(ico, 2)?;
    let count = usize::from(read_u16(ico, 4)?);
    if reserved != 0 || icon_type != 1 {
        return Err(format!(
            "expected ICO header (reserved=0, type=1), got reserved={reserved}, type={icon_type}"
        ));
    }
    if count == 0 {
        return Err("icon contains no images".into());
    }
    let dir_end = 6usize
        .checked_add(count.checked_mul(16).ok_or("icon entry count overflow")?)
        .ok_or("icon directory size overflow")?;
    if ico.len() < dir_end {
        return Err("file truncated inside ICONDIRENTRY table".into());
    }

    let mut res = Vec::with_capacity(ico.len() + count * 64 + 128);
    // Every `.res` file begins with an empty null resource header (type 0, name 0).
    write_resource_header(&mut res, 0, 0, 0, 0, 0);

    let mut group = Vec::with_capacity(6 + count * 14);
    group.extend_from_slice(&0u16.to_le_bytes()); // idReserved
    group.extend_from_slice(&1u16.to_le_bytes()); // idType = ICO
    group.extend_from_slice(&(count as u16).to_le_bytes()); // idCount

    for idx in 0..count {
        let entry = 6 + idx * 16;
        let width = ico[entry];
        let height = ico[entry + 1];
        let color_count = ico[entry + 2];
        let planes = read_u16(ico, entry + 4)?;
        let bit_count = read_u16(ico, entry + 6)?;
        let size = read_u32(ico, entry + 8)?;
        let offset = read_u32(ico, entry + 12)?;

        let start = usize::try_from(offset).map_err(|_| "icon image offset overflow")?;
        let len = usize::try_from(size).map_err(|_| "icon image size overflow")?;
        if len == 0 {
            return Err(format!("icon image {idx} has zero length"));
        }
        let end = start.checked_add(len).ok_or("icon image range overflow")?;
        let image = ico
            .get(start..end)
            .ok_or_else(|| format!("icon image {idx} extends past end of file"))?;

        let id = u16::try_from(idx + 1).map_err(|_| "too many icon images for u16 ID")?;
        write_resource_entry(&mut res, RT_ICON, id, MEM_ICON, LANG_EN_US, image);

        // Some PNG-in-ICO encoders store planes=0; Windows expects 1 in GRPICONDIRENTRY.
        let normalized_planes = if planes == 0 { 1 } else { planes };
        group.push(width);
        group.push(height);
        group.push(color_count);
        group.push(0); // bReserved
        group.extend_from_slice(&normalized_planes.to_le_bytes());
        group.extend_from_slice(&bit_count.to_le_bytes());
        group.extend_from_slice(&size.to_le_bytes());
        group.extend_from_slice(&id.to_le_bytes());
    }

    write_resource_entry(
        &mut res,
        RT_GROUP_ICON,
        GROUP_ICON_ID,
        MEM_GROUP_ICON,
        LANG_EN_US,
        &group,
    );

    Ok(res)
}

fn write_resource_entry(
    out: &mut Vec<u8>,
    res_type: u16,
    res_id: u16,
    memory_flags: u16,
    language_id: u16,
    data: &[u8],
) {
    let data_size = u32::try_from(data.len()).expect("icon resource exceeds u32 size");
    write_resource_header(out, data_size, res_type, res_id, memory_flags, language_id);
    out.extend_from_slice(data);
    let pad = (4 - (out.len() % 4)) % 4;
    out.resize(out.len() + pad, 0);
}

fn write_resource_header(
    out: &mut Vec<u8>,
    data_size: u32,
    res_type: u16,
    res_id: u16,
    memory_flags: u16,
    language_id: u16,
) {
    out.extend_from_slice(&data_size.to_le_bytes());
    out.extend_from_slice(&HEADER_SIZE.to_le_bytes());
    // Numeric resource type and name are encoded as 0xFFFF followed by the 16-bit ID.
    out.extend_from_slice(&0xFFFFu16.to_le_bytes());
    out.extend_from_slice(&res_type.to_le_bytes());
    out.extend_from_slice(&0xFFFFu16.to_le_bytes());
    out.extend_from_slice(&res_id.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // DataVersion
    out.extend_from_slice(&memory_flags.to_le_bytes());
    out.extend_from_slice(&language_id.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // Version
    out.extend_from_slice(&0u32.to_le_bytes()); // Characteristics
}

fn read_u16(bytes: &[u8], offset: usize) -> Result<u16, String> {
    let slice = bytes
        .get(offset..offset + 2)
        .ok_or("unexpected EOF reading u16")?;
    Ok(u16::from_le_bytes([slice[0], slice[1]]))
}

fn read_u32(bytes: &[u8], offset: usize) -> Result<u32, String> {
    let slice = bytes
        .get(offset..offset + 4)
        .ok_or("unexpected EOF reading u32")?;
    Ok(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}
