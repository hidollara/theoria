use super::{CheckError, ResolveError};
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
    Check {
        path: PathBuf,
        cause: Box<CheckError>,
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
            Self::Check { path, cause } => write!(f, "{}: {cause}", path.display()),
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
            Self::Check { cause, .. } => Some(cause.as_ref()),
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
    use crate::semantics::{
        BindingType, CheckedBindingBody, ExprKind, Type, TypeTarget, check_library,
        resolve_library_binding_types,
    };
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
    fn an_imported_value_keeps_the_type_inferred_in_its_definition() {
        let files = Files::new();
        files.write(
            "main.ito",
            r#"
            @import("./controls.ito") module controls
            type Width: {}
            value = controls.width
            copied = controls.identity<controls.Width>(value)
            "#,
        );
        files.write(
            "controls.ito",
            "@export type Width: {}\nraw: Width\n@export width = raw: Width\n@export identity<T>: [T] T",
        );
        let lib = check_library(&files.0, Path::new("main.ito")).unwrap();
        let main = &lib.files[0].module;
        let controls = &lib.files[1].module;
        let imported = controls.bindings[1];
        let value = lib.binding(main.bindings[0]).unwrap();
        let CheckedBindingBody::Definition(value) = &value.body else {
            panic!("expected a checked definition");
        };
        assert_eq!(value.kind, ExprKind::Reference(imported));
        assert_eq!(&value.ty, lib.binding(imported).unwrap().ty());
        assert_eq!(&value.ty, lib.binding(main.bindings[1]).unwrap().ty());
        let Type::Named {
            target: TypeTarget::Declaration(id),
            ..
        } = value.ty
        else {
            panic!("expected a named type");
        };
        assert_eq!(id, crate::semantics::TypeId(1));
    }

    #[test]
    fn an_imported_value_must_be_exported() {
        let files = Files::new();
        let text = "@import(\"./controls.ito\") module controls\nvalue = controls.";
        files.write("main.ito", &format!("{text}width"));
        files.write("controls.ito", "type Width: {}\nwidth: Width");
        let error = check_library(&files.0, Path::new("main.ito")).unwrap_err();
        assert!(matches!(error, LibraryError::Resolve {
            path,
            cause: ResolveError::PrivateName { name, cursor: Some(cursor) },
        } if path.ends_with("main.ito") && name.as_ref() == "width" && cursor.offset == text.len()));
    }

    #[test]
    fn a_constructor_has_the_same_file_visibility_as_its_type() {
        let files = Files::new();
        files.write(
            "main.ito",
            "@import(\"./controls.ito\") module controls\nvalue = controls.Panel()",
        );
        files.write("controls.ito", "@export type Panel = [] {}");
        let checked = check_library(&files.0, Path::new("main.ito")).unwrap();
        assert_eq!(
            checked
                .binding(checked.files[0].module.bindings[0])
                .unwrap()
                .ty(),
            &Type::Named {
                target: TypeTarget::Declaration(crate::semantics::TypeId(0)),
                arguments: vec![],
            },
        );

        files.write("controls.ito", "type Panel = [] {}");
        let error = check_library(&files.0, Path::new("main.ito")).unwrap_err();
        assert!(matches!(error, LibraryError::Resolve {
            path,
            cause: ResolveError::PrivateName { name, .. },
        } if path.ends_with("main.ito") && name.as_ref() == "Panel"));
    }

    #[test]
    fn members_are_visible_across_files_only_when_exported() {
        let files = Files::new();
        let prefix = "@import(\"./controls.ito\") module controls\nvalue = controls.box.";
        files.write(
            "controls.ito",
            "type Width: {}\ntype Box: { @export width: Width, privateWidth: Width }\n@export box: Box",
        );
        files.write("main.ito", &format!("{prefix}width"));
        let checked = check_library(&files.0, Path::new("main.ito")).unwrap();
        let value = checked
            .binding(checked.files[0].module.bindings[0])
            .unwrap();
        let CheckedBindingBody::Definition(value) = &value.body else {
            panic!("expected a checked member access");
        };
        let ExprKind::Member { member, .. } = value.kind else {
            panic!("expected a member access");
        };
        assert_eq!(
            checked.member_declaration(member).unwrap().name.as_ref(),
            "width"
        );

        files.write("main.ito", &format!("{prefix}privateWidth"));
        let error = check_library(&files.0, Path::new("main.ito")).unwrap_err();
        assert!(matches!(error, LibraryError::Resolve {
            path,
            cause: ResolveError::PrivateName { name, cursor: Some(cursor) },
        } if path.ends_with("main.ito") && name.as_ref() == "privateWidth" && cursor.offset == prefix.len()));
    }

    #[test]
    fn a_caller_does_not_provide_the_type_of_an_imported_definition() {
        let files = Files::new();
        files.write(
            "main.ito",
            "@import(\"./controls.ito\") module controls\nvalue = controls.width: *controls.Width",
        );
        let text = "@export type Width: {}\n@export ";
        files.write("controls.ito", &format!("{text}width = *()"));
        let error = check_library(&files.0, Path::new("main.ito")).unwrap_err();
        assert!(matches!(error, LibraryError::Check {
            path,
            cause,
        } if path.ends_with("controls.ito")
            && matches!(*cause, CheckError::CannotInferArrayElement { cursor: Some(cursor) } if cursor.offset == text.len())));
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
