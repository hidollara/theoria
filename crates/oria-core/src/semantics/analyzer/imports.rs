use super::{CheckError, Library, analyze};
use crate::syntax::{AttributeArg, Module, ModuleItem};
use crate::{Cursor, ParseError, parse};
use std::{
    error::Error,
    fmt,
    fs::{self, File},
    io::{self, BufReader},
    path::{Path, PathBuf},
};

/// Analyze a library from a root file, loading external module bodies as needed.
/// Relative import paths are resolved from the containing file's directory.
/// Each external module declaration defines its own module.
pub fn analyze_from_path(path: impl AsRef<Path>) -> Result<Library, FileAnalysisError> {
    analyze_from_path_with_sources(path, |_| {})
}

/// Analyze a library, reporting the root and transitive imports as they are opened.
/// Each requested path is reported before access, followed by its canonical target
/// if different. Repeated imports may report the same path more than once.
pub fn analyze_from_path_with_sources(
    path: impl AsRef<Path>,
    mut on_source: impl FnMut(&Path),
) -> Result<Library, FileAnalysisError> {
    let root = load_module(path.as_ref(), None, &mut Vec::new(), &mut on_source)?;
    analyze(&root).map_err(FileAnalysisError::Check)
}

#[derive(Debug)]
pub enum FileAnalysisError {
    Read {
        path: PathBuf,
        source: io::Error,
    },
    Parse {
        path: PathBuf,
        source: ParseError,
    },
    InvalidImport {
        path: PathBuf,
        cursor: Option<Cursor>,
        message: &'static str,
    },
    ImportCycle {
        chain: Vec<PathBuf>,
        cursor: Option<Cursor>,
    },
    Check(Vec<CheckError>),
}

impl fmt::Display for FileAnalysisError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Read { path, source } => write!(f, "cannot read {}: {source}", path.display()),
            Self::Parse { path, source } => write!(f, "{}: {source}", path.display()),
            Self::InvalidImport {
                path,
                cursor,
                message,
            } => {
                write!(f, "{}: {message}", path.display())?;
                if let Some(cursor) = cursor {
                    write!(f, " at line {}, column {}", cursor.line, cursor.column)?;
                }
                Ok(())
            }
            Self::ImportCycle { chain, cursor } => {
                f.write_str("cyclic module import")?;
                if let Some(cursor) = cursor {
                    write!(
                        f,
                        " at line {}, column {} of the importing file",
                        cursor.line, cursor.column
                    )?;
                }
                for (index, file) in chain.iter().enumerate() {
                    let separator = if index == 0 { ": " } else { " -> " };
                    write!(f, "{separator}{}", file.display())?;
                }
                Ok(())
            }
            Self::Check(errors) => {
                f.write_str("library analysis failed")?;
                for error in errors {
                    write!(f, "\n{error}")?;
                }
                Ok(())
            }
        }
    }
}

impl Error for FileAnalysisError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Read { source, .. } => Some(source),
            Self::Parse { source, .. } => Some(source),
            _ => None,
        }
    }
}

fn load_module(
    requested: &Path,
    import_cursor: Option<Cursor>,
    active: &mut Vec<PathBuf>,
    on_source: &mut impl FnMut(&Path),
) -> Result<Module, FileAnalysisError> {
    on_source(requested);
    let path = fs::canonicalize(requested).map_err(|source| FileAnalysisError::Read {
        path: requested.to_owned(),
        source,
    })?;
    if requested != path {
        on_source(&path);
    }
    if let Some(start) = active.iter().position(|file| file == &path) {
        let mut chain = active[start..].to_vec();
        chain.push(path);
        return Err(FileAnalysisError::ImportCycle {
            chain,
            cursor: import_cursor,
        });
    }
    let file = File::open(&path).map_err(|source| FileAnalysisError::Read {
        path: path.clone(),
        source,
    })?;
    let mut module = parse(BufReader::new(file)).map_err(|source| FileAnalysisError::Parse {
        path: path.clone(),
        source,
    })?;
    active.push(path.clone());
    let result = expand_imports(&mut module, &path, active, on_source);
    active.pop();
    result?;
    Ok(module)
}

fn expand_imports(
    module: &mut Module,
    source_file: &Path,
    active: &mut Vec<PathBuf>,
    on_source: &mut impl FnMut(&Path),
) -> Result<(), FileAnalysisError> {
    let directory = source_file
        .parent()
        .expect("a source file has a parent directory");
    for declaration in &mut module.items {
        let mut imports = declaration
            .attributes
            .iter()
            .filter(|attribute| attribute.name.as_str() == "import");
        let import = imports.next();
        let invalid = |cursor, message| FileAnalysisError::InvalidImport {
            path: source_file.to_owned(),
            cursor,
            message,
        };
        if let ModuleItem::ExternalModule { name } = &declaration.item {
            let import = import.ok_or_else(|| {
                invalid(
                    name.cursor,
                    "an external module requires @import with an explicit path",
                )
            })?;
            if let Some(duplicate) = imports.next() {
                return Err(invalid(
                    duplicate.name.cursor,
                    "duplicate @import attribute",
                ));
            }
            let Some(AttributeArg::String(path)) = &import.argument else {
                return Err(invalid(
                    import.name.cursor,
                    "@import requires a string path",
                ));
            };
            if path.is_empty() {
                return Err(invalid(
                    import.name.cursor,
                    "@import requires a nonempty path",
                ));
            }
            let body = load_module(
                &directory.join(path.as_ref()),
                import.name.cursor,
                active,
                on_source,
            )?;
            declaration.item = ModuleItem::Module {
                name: name.clone(),
                body,
            };
        } else {
            if let Some(import) = import {
                return Err(invalid(
                    import.name.cursor,
                    "@import requires an external module declaration",
                ));
            }
            if let ModuleItem::Module { body, .. } = &mut declaration.item {
                expand_imports(body, source_file, active, on_source)?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::semantics::{CheckError, ResolveError};
    use std::sync::atomic::{AtomicU64, Ordering};

    struct Sources(PathBuf);

    impl Sources {
        fn new(files: &[(&str, &str)]) -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let root = loop {
                let id = NEXT.fetch_add(1, Ordering::Relaxed);
                let path =
                    std::env::temp_dir().join(format!("oria-imports-{}-{id}", std::process::id()));
                match fs::create_dir(&path) {
                    Ok(()) => break Self(path),
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                    Err(error) => panic!("cannot create temporary source directory: {error}"),
                }
            };
            for &(name, source) in files {
                let path = root.0.join(name);
                fs::create_dir_all(path.parent().unwrap()).unwrap();
                fs::write(path, source).unwrap();
            }
            root
        }

        fn analyze(&self) -> Result<Library, FileAnalysisError> {
            analyze_from_path(self.0.join("main.ito"))
        }
    }

    impl Drop for Sources {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn an_import_uses_the_containing_files_directory_and_preserves_exports() {
        let files = Sources::new(&[
            (
                "main.ito",
                r#"
                @export @import("./ui/controls.ito") module ui
                item = <ui.parts.widget.Panel/>
            "#,
            ),
            (
                "ui/controls.ito",
                r#"
                @export module parts { @export @import("./panel.ito") module widget }
            "#,
            ),
            ("ui/panel.ito", "@export @tag type Panel = [] {}"),
        ]);
        let library = files.analyze().unwrap();
        let ui = library.exports().module("ui").unwrap();
        let widget = ui.module("parts").unwrap().module("widget").unwrap();
        assert!(widget.type_id("Panel").is_some());
    }

    #[test]
    fn tracks_sources_through_nested_modules_including_a_missing_import() {
        let files = Sources::new(&[
            ("main.ito", r#"@import("ui/main.ito") module ui"#),
            (
                "ui/main.ito",
                r#"module controls { @import("button.ito") module button }"#,
            ),
        ]);
        let root = fs::canonicalize(&files.0).unwrap();
        let mut paths = Vec::new();
        let result = analyze_from_path_with_sources(root.join("main.ito"), |path| {
            paths.push(path.to_owned());
        });
        assert!(
            matches!(result, Err(FileAnalysisError::Read { path, .. }) if path == root.join("ui/button.ito"))
        );
        assert_eq!(
            paths,
            ["main.ito", "ui/main.ito", "ui/button.ito"].map(|path| root.join(path))
        );
    }

    #[test]
    fn two_declarations_reading_the_same_file_define_distinct_types() {
        let files = Sources::new(&[
            (
                "main.ito",
                r#"
                @import("./panel.ito") module b
                @import("./branch/c.ito") module c
                direct = b.Panel()
                indirect = c.b.Panel()
            "#,
            ),
            (
                "branch/c.ito",
                r#"@export @import("../panel.ito") module b"#,
            ),
            ("panel.ito", "@export type Panel: [] {}"),
        ]);
        let library = files.analyze().unwrap();
        assert_ne!(library.bindings[0].ty(), library.bindings[1].ty());
    }

    #[test]
    fn an_active_file_cannot_be_loaded_again_through_another_path() {
        let files = Sources::new(&[
            ("main.ito", r#"@import("./child/loop.ito") module child"#),
            ("child/loop.ito", r#"@import("../main.ito") module parent"#),
        ]);
        let FileAnalysisError::ImportCycle { chain, cursor } = files.analyze().unwrap_err() else {
            panic!("expected an import cycle");
        };
        assert_eq!(
            chain,
            ["main.ito", "child/loop.ito", "main.ito"]
                .map(|name| fs::canonicalize(files.0.join(name)).unwrap())
        );
        assert!(cursor.is_some());
    }

    #[test]
    fn an_external_module_requires_an_explicit_string_path() {
        for (text, expected) in [
            (
                "module ui",
                "an external module requires @import with an explicit path",
            ),
            ("@import(ui) module ui", "@import requires a string path"),
            (
                r#"@import("") module ui"#,
                "@import requires a nonempty path",
            ),
            (
                r#"@import("ui.ito") @import("ui.ito") module ui"#,
                "duplicate @import attribute",
            ),
            (
                r#"@import("ui.ito") module ui {}"#,
                "@import requires an external module declaration",
            ),
        ] {
            let files = Sources::new(&[("main.ito", text), ("ui.ito", "")]);
            assert!(matches!(
                files.analyze(),
                Err(FileAnalysisError::InvalidImport { message, cursor: Some(_), .. })
                    if message == expected
            ));
        }
    }

    #[test]
    fn an_external_module_keeps_private_names_private() {
        let files = Sources::new(&[
            (
                "main.ito",
                r#"@import("ui.ito") module ui hidden = ui.Hidden()"#,
            ),
            ("ui.ito", "type Hidden: [] {}"),
        ]);
        assert!(matches!(
            files.analyze(),
            Err(FileAnalysisError::Check(errors))
                if matches!(errors.as_slice(), [CheckError::Resolve(ResolveError::PrivateName { .. })])
        ));
    }

    #[test]
    fn a_parse_error_reports_the_imported_file() {
        let files = Sources::new(&[
            ("main.ito", r#"@import("./ui.ito") module ui"#),
            ("ui.ito", "type"),
        ]);
        assert!(matches!(
            files.analyze(),
            Err(FileAnalysisError::Parse { path, .. }) if path.ends_with("ui.ito")
        ));
    }
}
