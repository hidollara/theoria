use super::ResolveError;
use crate::{Cursor, ParseError, parse, syntax};
use std::{
    collections::HashMap,
    error::Error,
    fmt,
    fs::File,
    io::{self, BufReader},
    path::{Component, Path, PathBuf},
};

#[derive(Debug)]
pub enum LibraryError {
    Io {
        path: PathBuf,
        cause: io::Error,
    },
    Parse {
        path: PathBuf,
        cause: ParseError,
    },
    Resolve {
        path: PathBuf,
        cause: ResolveError,
    },
    Import {
        path: PathBuf,
        cursor: Option<Cursor>,
        message: &'static str,
    },
}

impl fmt::Display for LibraryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io { path, cause } => write!(f, "{}: {cause}", path.display()),
            Self::Parse { path, cause } => write!(f, "{}: {cause}", path.display()),
            Self::Resolve { path, cause } => write!(f, "{}: {cause}", path.display()),
            Self::Import { path, message, .. } => write!(f, "{}: {message}", path.display()),
        }
    }
}

impl Error for LibraryError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Io { cause, .. } => Some(cause),
            Self::Parse { cause, .. } => Some(cause),
            Self::Resolve { cause, .. } => Some(cause),
            Self::Import { .. } => None,
        }
    }
}

pub(super) struct Source {
    pub(super) path: PathBuf,
    pub(super) module: syntax::Module,
    pub(super) imports: HashMap<usize, usize>,
}

pub(super) fn load(root: &Path, entry: &Path) -> Result<Vec<Source>, LibraryError> {
    let root = canonicalize(root)?;
    let entry = canonicalize(&root.join(entry))?;
    if !entry.starts_with(&root) {
        return Err(LibraryError::Import {
            path: entry,
            cursor: None,
            message: "the entry file is outside the library",
        });
    }
    let mut ids = HashMap::from([(entry.clone(), 0)]);
    let mut files = vec![read(entry)?];
    let mut index = 0;
    while index < files.len() {
        let mut imports = Vec::new();
        collect_imports(&files[index].module, &files[index].path, &mut imports)?;
        for (offset, cursor, relative) in imports {
            let source_path = &files[index].path;
            let path = canonicalize(
                &source_path
                    .parent()
                    .expect("a source file has a parent")
                    .join(relative),
            )?;
            if !path.starts_with(&root) {
                return Err(LibraryError::Import {
                    path: source_path.clone(),
                    cursor,
                    message: "the imported file is outside the library",
                });
            }
            let id = match ids.get(&path) {
                Some(&id) => id,
                None => {
                    let id = files.len();
                    files.push(read(path.clone())?);
                    ids.insert(path, id);
                    id
                }
            };
            files[index].imports.insert(offset, id);
        }
        index += 1;
    }
    Ok(files)
}

fn collect_imports(
    module: &syntax::Module,
    source: &Path,
    imports: &mut Vec<(usize, Option<Cursor>, PathBuf)>,
) -> Result<(), LibraryError> {
    for item in &module.items {
        let mut attrs = item
            .attributes
            .iter()
            .filter(|attr| attr.name.as_str() == "import");
        let import = attrs.next();
        if let Some(extra) = attrs.next() {
            return Err(LibraryError::Import {
                path: source.into(),
                cursor: extra.name.cursor,
                message: "duplicate @import",
            });
        }
        if let syntax::ModuleItem::ExternalModule { name } = &item.item {
            let invalid = || LibraryError::Import {
                path: source.into(),
                cursor: import.and_then(|attr| attr.name.cursor).or(name.cursor),
                message: "an external module requires @import with a relative file path",
            };
            let Some(syntax::AttributeArg::String(path)) =
                import.and_then(|attr| attr.argument.as_ref())
            else {
                return Err(invalid());
            };
            let path = Path::new(path.as_ref());
            if path.as_os_str().is_empty()
                || matches!(
                    path.components().next(),
                    Some(Component::Prefix(_) | Component::RootDir)
                )
            {
                return Err(invalid());
            }
            let cursor = name.cursor.expect("imports are read from a parsed file");
            imports.push((
                cursor.offset,
                import.and_then(|attr| attr.name.cursor),
                path.into(),
            ));
        } else if let Some(import) = import {
            return Err(LibraryError::Import {
                path: source.into(),
                cursor: import.name.cursor,
                message: "@import requires an external module declaration",
            });
        } else if let syntax::ModuleItem::Module { body, .. } = &item.item {
            collect_imports(body, source, imports)?;
        }
    }
    Ok(())
}

fn canonicalize(path: &Path) -> Result<PathBuf, LibraryError> {
    path.canonicalize().map_err(|cause| LibraryError::Io {
        path: path.into(),
        cause,
    })
}

fn read(path: PathBuf) -> Result<Source, LibraryError> {
    let input = File::open(&path).map_err(|cause| LibraryError::Io {
        path: path.clone(),
        cause,
    })?;
    let module = parse(BufReader::new(input)).map_err(|cause| LibraryError::Parse {
        path: path.clone(),
        cause,
    })?;
    Ok(Source {
        path,
        module,
        imports: HashMap::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::semantics::{BindingType, Type, TypeTarget, resolve_library_binding_types};
    use std::{
        env, fs,
        sync::atomic::{AtomicUsize, Ordering},
    };

    struct Files(PathBuf);

    impl Files {
        fn new() -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let path = env::temp_dir().join(format!(
                "oria-imports-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed),
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }

        fn write(&self, path: &str, text: &str) {
            let path = self.0.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
    }

    impl Drop for Files {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn imports_resolve_relative_to_the_declaring_file_and_share_type_identity() {
        let files = Files::new();
        files.write(
            "main.ito",
            r#"
            @import("./ui/controls.ito") module controls
            @import("./shared.ito") module shared
            a: controls.shared.Width
            b: shared.Width
        "#,
        );
        files.write(
            "ui/controls.ito",
            r#"
            @export @import("../shared.ito") module shared
            c: shared.Width
        "#,
        );
        files.write("shared.ito", "@export type Width: {}");

        let result = resolve_library_binding_types(&files.0, Path::new("main.ito")).unwrap();
        let [main, controls, shared] = result.files.as_slice() else {
            panic!("expected the entry and two imported files");
        };
        let Type::Named {
            target: TypeTarget::Declaration(id),
            ..
        } = main.bindings[0].ty
        else {
            panic!("expected a resolved type declaration");
        };
        let width = |name: &str| BindingType {
            name: name.into(),
            ty: Type::Named {
                target: TypeTarget::Declaration(id),
                arguments: vec![],
            },
        };
        assert_eq!(main.bindings, vec![width("a"), width("b")]);
        assert_eq!(controls.bindings, vec![width("c")]);
        assert!(shared.path.ends_with("shared.ito"));
        assert_eq!(result.type_declaration(id).unwrap().name.as_ref(), "Width");
    }

    #[test]
    fn a_type_in_another_file_must_be_exported() {
        let files = Files::new();
        let prefix = "@import(\"./controls.ito\") module controls\nvalue: controls.";
        files.write("main.ito", &format!("{prefix}Width"));
        files.write("controls.ito", "type Width: {}");

        let error = resolve_library_binding_types(&files.0, Path::new("main.ito")).unwrap_err();
        let LibraryError::Resolve { path, cause } = error else {
            panic!("expected a name resolution error, got {error:?}");
        };
        assert!(path.ends_with("main.ito"));
        assert_eq!(
            cause,
            ResolveError::PrivateName {
                name: "Width".into(),
                cursor: Some(Cursor::default().advanced(prefix.chars())),
            }
        );
    }

    #[test]
    fn an_import_cannot_leave_the_library_root() {
        let files = Files::new();
        files.write("src/main.ito", r#"@import("../other.ito") module other"#);
        files.write("other.ito", "");

        let error =
            resolve_library_binding_types(&files.0.join("src"), Path::new("main.ito")).unwrap_err();
        assert!(
            matches!(error, LibraryError::Import { path, cursor: Some(_), message: "the imported file is outside the library" }
            if path.ends_with("main.ito"))
        );
    }
}
