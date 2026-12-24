//! Load the current Cargo package's Oria library from a build script.
//!
//! Add `oria-cargo` to `[build-dependencies]` and use the returned library
//! as the input to code generation.
//!
//! ```no_run
//! fn main() -> Result<(), Box<dyn std::error::Error>> {
//!     let library = oria_cargo::analyze()?;
//!     // Generate code from library.exports() and library.bindings.
//!     Ok(())
//! }
//! ```

use oria_core::semantics::{Library, analyze_from_path_with_sources};
use std::{collections::BTreeSet, env, error::Error, path::PathBuf};

/// Analyze `lib.ito` next to the consuming package's `Cargo.toml`.
/// Tell Cargo to rerun the build script when any of its source files changes.
pub fn analyze() -> Result<Library, Box<dyn Error>> {
    let directory = env::var_os("CARGO_MANIFEST_DIR")
        .ok_or("CARGO_MANIFEST_DIR is required to locate the Oria library")?;
    let mut sources = BTreeSet::new();
    let library =
        analyze_from_path_with_sources(PathBuf::from(directory).join("lib.ito"), |path| {
            sources.insert(path.to_owned());
        })?;
    for path in sources {
        let path = path
            .to_str()
            .filter(|path| !path.contains(['\r', '\n']))
            .ok_or_else(|| format!("source path cannot be tracked by Cargo: {path:?}"))?;
        println!("cargo::rerun-if-changed={path}");
    }
    Ok(library)
}
