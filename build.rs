fn main() {
    let config = slint_build::CompilerConfiguration::new().with_style("fluent".into());
    slint_build::compile_with_config("ui/app.slint", config).unwrap();
    #[cfg(windows)]
    winresource::WindowsResource::new().set_icon("ui/icon.ico").compile().unwrap();
}
