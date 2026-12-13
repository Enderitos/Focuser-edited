fn main() {
    #[cfg(feature = "native-slint")]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let config = slint_build::CompilerConfiguration::new()
            .with_style("fluent-dark".into())
            .embed_resources(slint_build::EmbedResourcesKind::EmbedFiles);
        slint_build::compile_with_config("native-ui/websites.slint", config)
            .expect("compile Websites preview");
    }

    #[cfg(feature = "desktop")]
    tauri_build::build();
}
