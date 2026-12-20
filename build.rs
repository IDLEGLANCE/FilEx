fn main() {
    let config = slint_build::CompilerConfiguration::new()
        .with_edition((1, 19))
        .embed_resources(slint_build::EmbedResourcesKind::EmbedFiles);
    slint_build::compile_with_config("ui/app-window.slint", config)
        .expect("Slint UI could not be compiled");
    #[cfg(windows)]
    embed_windows_icon();
}

#[cfg(windows)]
fn embed_windows_icon() {
    use std::{env, path::PathBuf};

    let target = env::var("TARGET").unwrap();
    if !target.ends_with("windows-msvc") {
        return;
    }

    println!("cargo:rerun-if-changed=windows.rc");
    println!("cargo:rerun-if-changed=ui/assets/filex.ico");
    let out_dir = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let resource = out_dir.join("filex.res");
    std::fs::write(
        out_dir.join("filex-version.h"),
        format!(
            "#define FILEX_VERSION {},{},{},0\n#define FILEX_VERSION_TEXT \"{}\\0\"\n",
            env!("CARGO_PKG_VERSION_MAJOR"),
            env!("CARGO_PKG_VERSION_MINOR"),
            env!("CARGO_PKG_VERSION_PATCH"),
            env!("CARGO_PKG_VERSION"),
        ),
    )
    .expect("Could not write Windows version information");
    let mut compiler = cc::windows_registry::find(&target, "rc.exe")
        .unwrap_or_else(|| std::process::Command::new("rc.exe"));
    let status = compiler
        .args(["/nologo", "/I"])
        .arg(&out_dir)
        .arg("/fo")
        .arg(&resource)
        .arg("windows.rc")
        .status()
        .expect("The Windows SDK resource compiler is required to embed the FilEx icon");
    assert!(
        status.success(),
        "The FilEx Windows icon could not be embedded"
    );
    println!(
        "cargo:rustc-link-arg-bin={}={}",
        env!("CARGO_PKG_NAME"),
        resource.display()
    );
}
