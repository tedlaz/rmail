fn main() {
    // UI texts are English; translations/<lang>/LC_MESSAGES/rmail.po are built into the program.
    let config = slint_build::CompilerConfiguration::new()
        .with_style("fluent".into())
        .with_bundled_translations("translations")
        .with_default_translation_context(slint_build::DefaultTranslationContext::None);
    slint_build::compile_with_config("ui/app.slint", config).unwrap();
    #[cfg(windows)]
    winresource::WindowsResource::new().set_icon("ui/icon.ico").compile().unwrap();
}
