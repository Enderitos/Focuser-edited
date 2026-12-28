fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows")
        && std::env::var_os("CARGO_FEATURE_NATIVE_TRAY").is_some()
        && std::env::var_os("CARGO_FEATURE_DESKTOP").is_none()
    {
        embed_native_resources();
    }

    #[cfg(feature = "native-slint")]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let config = slint_build::CompilerConfiguration::new()
            .with_style("fluent-dark".into())
            .embed_resources(slint_build::EmbedResourcesKind::EmbedFiles);
        slint_build::compile_with_config("native-ui/websites.slint", config)
            .expect("compile the Focuser desktop UI");
    }

    #[cfg(feature = "desktop")]
    tauri_build::build();
}

// Windows resource records embed all images from the existing ICO without a
// resource compiler dependency. Explorer selects the appropriate DPI size.
fn embed_native_resources() {
    use std::{env, fs, path::PathBuf, process::Command};

    fn word(out: &mut Vec<u8>, value: u16) {
        out.extend_from_slice(&value.to_le_bytes());
    }
    fn dword(out: &mut Vec<u8>, value: u32) {
        out.extend_from_slice(&value.to_le_bytes());
    }
    fn record(out: &mut Vec<u8>, kind: u16, id: u16, bytes: &[u8]) {
        dword(out, bytes.len() as u32);
        dword(out, 32);
        word(out, 0xffff);
        word(out, kind);
        word(out, 0xffff);
        word(out, id);
        dword(out, 0);
        word(out, 0x1030);
        word(out, 0x409);
        dword(out, 0);
        dword(out, 0);
        out.extend_from_slice(bytes);
        while out.len() % 4 != 0 {
            out.push(0);
        }
    }

    fn version_block(key: &str, value: &[u8], text: bool, children: &[Vec<u8>]) -> Vec<u8> {
        let mut out = Vec::new();
        word(&mut out, 0);
        word(
            &mut out,
            (if text { value.len() / 2 } else { value.len() }) as u16,
        );
        word(&mut out, u16::from(text));
        for unit in key.encode_utf16().chain([0]) {
            word(&mut out, unit);
        }
        out.resize(out.len().next_multiple_of(4), 0);
        out.extend_from_slice(value);
        for child in children {
            out.resize(out.len().next_multiple_of(4), 0);
            out.extend_from_slice(child);
        }
        let length = out.len() as u16;
        out[..2].copy_from_slice(&length.to_le_bytes());
        out
    }

    let version = env!("CARGO_PKG_VERSION");
    let major = env!("CARGO_PKG_VERSION_MAJOR")
        .parse::<u16>()
        .expect("PE major version");
    let minor = env!("CARGO_PKG_VERSION_MINOR")
        .parse::<u16>()
        .expect("PE minor version");
    let patch = env!("CARGO_PKG_VERSION_PATCH")
        .parse::<u16>()
        .expect("PE patch version");
    let high = u32::from(major) << 16 | u32::from(minor);
    let low = u32::from(patch) << 16;
    // VS_FIXEDFILEINFO, with Windows NT / executable as OS and file type.
    let fixed: Vec<_> = [
        0xfeef04bd, 0x10000, high, low, high, low, 0x3f, 0, 0x40004, 1, 0, 0, 0,
    ]
    .into_iter()
    .flat_map(u32::to_le_bytes)
    .collect();
    let strings = [
        ("FileDescription", "Focuser"),
        ("FileVersion", version),
        ("ProductName", "Focuser"),
        ("ProductVersion", version),
    ]
    .map(|(key, value)| {
        let bytes: Vec<_> = value
            .encode_utf16()
            .chain([0])
            .flat_map(u16::to_le_bytes)
            .collect();
        version_block(key, &bytes, true, &[])
    });
    // English (0x0409), Unicode (1200 / 0x04b0).
    let table = version_block("040904b0", &[], true, &strings);
    let string_info = version_block("StringFileInfo", &[], true, &[table]);
    let translation = version_block("Translation", &[0x09, 0x04, 0xb0, 0x04], false, &[]);
    let var_info = version_block("VarFileInfo", &[], true, &[translation]);
    let version_info = version_block("VS_VERSION_INFO", &fixed, false, &[string_info, var_info]);
    let ico = fs::read("icons/icon.ico").expect("read Focuser icon");
    let count = u16::from_le_bytes([ico[4], ico[5]]);
    let mut resource = Vec::new();
    // The resource format starts with a null header.
    dword(&mut resource, 0);
    dword(&mut resource, 32);
    word(&mut resource, 0xffff);
    word(&mut resource, 0);
    word(&mut resource, 0xffff);
    word(&mut resource, 0);
    resource.extend_from_slice(&[0; 16]);
    let mut group = ico[..6].to_vec();
    for index in 0..count {
        let entry = &ico[6 + usize::from(index) * 16..][..16];
        let length = u32::from_le_bytes(entry[8..12].try_into().unwrap()) as usize;
        let offset = u32::from_le_bytes(entry[12..16].try_into().unwrap()) as usize;
        group.extend_from_slice(&entry[..12]);
        word(&mut group, index + 1);
        record(&mut resource, 3, index + 1, &ico[offset..offset + length]);
    }
    record(&mut resource, 14, 1, &group);
    record(&mut resource, 16, 1, &version_info);
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let res = out.join("focuser.res");
    fs::write(&res, resource).expect("write Windows executable resources");
    let link_file = if env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("gnu") {
        let object = out.join("focuser-resources.o");
        let target = env::var("TARGET").unwrap();
        let compiler = env::var(format!("RC_{}", target.replace('-', "_")))
            .or_else(|_| env::var("RC"))
            .unwrap_or_else(|_| {
                format!(
                    "{}-windres",
                    target.replace("pc-windows-gnu", "w64-mingw32")
                )
            });
        let status = Command::new(compiler)
            .args(["-J", "res", "-O", "coff", "-i"])
            .arg(&res)
            .arg("-o")
            .arg(&object)
            .status()
            .expect("run windres");
        assert!(
            status.success(),
            "could not convert Focuser executable resources"
        );
        object
    } else {
        res
    };
    println!(
        "cargo:rustc-link-arg-bin=focuser-ui={}",
        link_file.display()
    );
    println!("cargo:rerun-if-changed=icons/icon.ico");
}
