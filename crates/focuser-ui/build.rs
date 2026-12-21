fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows")
        && std::env::var_os("CARGO_FEATURE_NATIVE_TRAY").is_some()
        && std::env::var_os("CARGO_FEATURE_DESKTOP").is_none()
    {
        embed_native_icon();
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
fn embed_native_icon() {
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
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let res = out.join("focuser-icon.res");
    fs::write(&res, resource).expect("write Windows icon resources");
    let link_file = if env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("gnu") {
        let object = out.join("focuser-icon.o");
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
        assert!(status.success(), "could not convert Focuser icon resources");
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
