//! Windows builds: give the exe its icon, version details and manifest. Other systems:
//! nothing. The target decides, not the machine building (the Mac build is also
//! checked from Windows).

use std::path::Path;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") || std::env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("msvc") {
        return;
    }
    let here = std::env::var("CARGO_MANIFEST_DIR").expect("cargo sets it");
    let ico = Path::new(&here).join("../../packaging/windows/oneCursor.ico");
    let manifest = Path::new(&here).join("oneCursor.manifest");
    println!("cargo:rerun-if-changed={}", ico.display());
    println!("cargo:rerun-if-changed={}", manifest.display());
    println!("cargo:rustc-link-arg-bins=/MANIFEST:EMBED");
    println!("cargo:rustc-link-arg-bins=/MANIFESTINPUT:{}", manifest.display());
    println!("cargo:rustc-link-arg-bins=/MANIFESTUAC:NO");
    let Ok(icon) = std::fs::read(&ico) else {
        println!("cargo:warning=no icon at {}", ico.display());
        return;
    };
    let out = Path::new(&std::env::var("OUT_DIR").expect("cargo sets it")).join("oneCursor.res");
    std::fs::write(&out, resources(&icon)).expect("write resources");
    println!("cargo:rustc-link-arg-bins={}", out.display());
}

fn pad(v: &mut Vec<u8>) {
    while !v.len().is_multiple_of(4) {
        v.push(0);
    }
}

/// One entry of a .res file: numeric type and name.
fn entry(res: &mut Vec<u8>, kind: u16, name: u16, lang: u16, data: &[u8]) {
    pad(res);
    res.extend((data.len() as u32).to_le_bytes());
    res.extend(32u32.to_le_bytes());
    for id in [kind, name] {
        res.extend(0xFFFFu16.to_le_bytes());
        res.extend(id.to_le_bytes());
    }
    res.extend(0u32.to_le_bytes()); // data version
    res.extend(0x1030u16.to_le_bytes()); // moveable, pure, discardable
    res.extend(lang.to_le_bytes());
    res.extend([0; 8]); // version, characteristics
    res.extend(data);
    pad(res);
}

fn resources(ico: &[u8]) -> Vec<u8> {
    const RT_ICON: u16 = 3;
    const RT_GROUP_ICON: u16 = 14;
    const RT_VERSION: u16 = 16;
    let u16_at = |o: usize| u16::from_le_bytes([ico[o], ico[o + 1]]);
    let u32_at = |o: usize| u32::from_le_bytes([ico[o], ico[o + 1], ico[o + 2], ico[o + 3]]) as usize;
    let mut res = Vec::new();
    entry(&mut res, 0, 0, 0, &[]);
    // The empty first entry marks a 32-bit .res file; its flags must be zero.
    res[24..28].fill(0);
    let n = u16_at(4);
    let mut group = ico[..6].to_vec();
    for i in 0..n {
        let e = 6 + 16 * i as usize;
        let (len, at) = (u32_at(e + 8), u32_at(e + 12));
        entry(&mut res, RT_ICON, i + 1, 0x0409, &ico[at..at + len]);
        group.extend(&ico[e..e + 12]);
        group.extend((i + 1).to_le_bytes());
    }
    entry(&mut res, RT_GROUP_ICON, 1, 0x0409, &group);
    entry(&mut res, RT_VERSION, 1, 0x0409, &version());
    res
}

/// A VERSIONINFO node: header, key, value, children; each aligned to 4 bytes.
fn node(key: &str, value: &[u8], value_len: u16, text: bool, children: &[Vec<u8>]) -> Vec<u8> {
    let mut v = vec![0u8; 2];
    v.extend(value_len.to_le_bytes());
    v.extend((text as u16).to_le_bytes());
    v.extend(key.encode_utf16().chain(Some(0)).flat_map(u16::to_le_bytes));
    pad(&mut v);
    v.extend(value);
    for c in children {
        pad(&mut v);
        v.extend(c);
    }
    let n = v.len() as u16;
    v[..2].copy_from_slice(&n.to_le_bytes());
    v
}

fn version() -> Vec<u8> {
    // A store package has its own name and numbering (packaging/windows/build-store.ps1).
    println!("cargo:rerun-if-env-changed=ONECURSOR_APP_VERSION");
    println!("cargo:rerun-if-env-changed=ONECURSOR_APP_NAME");
    let text = std::env::var("ONECURSOR_APP_VERSION").or_else(|_| std::env::var("CARGO_PKG_VERSION")).unwrap_or_default();
    let name = std::env::var("ONECURSOR_APP_NAME").unwrap_or_else(|_| "oneCursor".into());
    let mut parts = text.split('.').map(|p| p.parse::<u32>().unwrap_or(0)).chain(std::iter::repeat(0));
    let mut part = || parts.next().unwrap_or(0);
    let (a, b, c) = (part(), part(), part());
    let (hi, lo) = (a << 16 | b, c << 16);
    let fixed: Vec<u8> = [0xFEEF_04BDu32, 0x0001_0000, hi, lo, hi, lo, 0x3F, 0, 0x0004_0004, 1, 0, 0, 0].iter().flat_map(|v| v.to_le_bytes()).collect();
    let strings: Vec<Vec<u8>> = [
        ("CompanyName", "Mahendra Shah"),
        ("FileDescription", &name),
        ("FileVersion", &text),
        ("InternalName", "oneCursor"),
        ("LegalCopyright", "© 2026 Mahendra Shah. MIT License."),
        ("OriginalFilename", "oneCursor.exe"),
        ("ProductName", &name),
        ("ProductVersion", &text),
    ]
    .iter()
    .map(|(k, s)| {
        let w: Vec<u8> = s.encode_utf16().chain(Some(0)).flat_map(u16::to_le_bytes).collect();
        node(k, &w, (w.len() / 2) as u16, true, &[])
    })
    .collect();
    let table = node("040904b0", &[], 0, true, &strings);
    let info = node("StringFileInfo", &[], 0, true, &[table]);
    let tr = node("Translation", &[0x09, 0x04, 0xB0, 0x04], 4, false, &[]);
    let var = node("VarFileInfo", &[], 0, true, &[tr]);
    node("VS_VERSION_INFO", &fixed, fixed.len() as u16, false, &[info, var])
}
