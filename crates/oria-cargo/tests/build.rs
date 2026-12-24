use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::time::SystemTime;

struct Project(PathBuf);

impl Project {
    fn new() -> Self {
        let timestamp = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path =
            std::env::temp_dir().join(format!("oria-cargo-{}-{timestamp}", std::process::id()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn a_build_script_rechecks_an_import_outside_the_package() {
    let project = Project::new();
    let package = project.0.join("widget");
    fs::create_dir_all(package.join("src")).unwrap();
    fs::create_dir_all(package.join("ui")).unwrap();
    fs::write(package.join("src/lib.rs"), "").unwrap();
    fs::write(
        package.join("Cargo.toml"),
        format!(
            r#"[package]
name = "widget"
version = "0.1.0"
edition = "2024"

[build-dependencies]
oria-cargo = {{ path = {:?} }}
"#,
            env!("CARGO_MANIFEST_DIR"),
        ),
    )
    .unwrap();
    fs::write(
        package.join("build.rs"),
        r#"fn main() -> Result<(), Box<dyn std::error::Error>> {
    let library = oria_cargo::analyze()?;
    let controls = library.exports().module("ui").unwrap().module("controls").unwrap();
    assert!(controls.type_id("Panel").is_some());
    Ok(())
}"#,
    )
    .unwrap();
    fs::write(
        package.join("lib.ito"),
        r#"@export @import("ui/mod.ito") module ui"#,
    )
    .unwrap();
    fs::write(
        package.join("ui/mod.ito"),
        r#"@export @import("../../controls.ito") module controls"#,
    )
    .unwrap();
    let controls = project.0.join("controls.ito");
    fs::write(&controls, "@export type Panel: {}").unwrap();

    let check = || {
        Command::new(env!("CARGO"))
            .args(["check", "--offline", "--quiet"])
            .current_dir(&package)
            .env("CARGO_TARGET_DIR", project.0.join("target"))
            .output()
            .unwrap()
    };
    let output = check();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );

    fs::write(&controls, "@export type Panel: {} value = missingControl").unwrap();
    let output = check();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{stderr}");
    assert!(stderr.contains("missingControl"), "{stderr}");
}
