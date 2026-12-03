//! Name resolution for Oria syntax.

mod check;
mod source;
mod values;

use self::values::ValueTarget;
use crate::{Cursor, syntax};
use std::{
    collections::HashMap,
    error::Error,
    fmt,
    path::{Path, PathBuf},
};

pub use self::check::{
    CheckError, CheckWarning, CheckedBinding, CheckedBindingBody, CheckedBindings, CheckedFile,
    CheckedLibrary, CheckedModule, CheckedTypeDefinition, ExprKind, LocalBinding,
    MemberDeclaration, MemberId, TypedExpr, check_bindings, check_library,
};
pub use self::source::LibraryError;
pub use self::values::{
    ValueDeclaration, ValueDefinition, ValueId, ValueReference, Values, resolve_values,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TypeId(usize);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TypeTarget {
    Declaration(TypeId),
    /// Position in the binding's type parameter list.
    Parameter(usize),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Type {
    Named {
        target: TypeTarget,
        arguments: Vec<Type>,
    },
    Array(Box<Type>),
    Function {
        parameters: Vec<Type>,
        result: Box<Type>,
    },
    Union(Vec<Type>),
}

#[derive(Debug, PartialEq, Eq)]
pub struct BindingType {
    pub name: Box<str>,
    pub ty: Type,
}

#[derive(Debug, PartialEq, Eq)]
pub struct TypeDeclaration {
    pub name: Box<str>,
    pub parameter_count: usize,
}

#[derive(Debug, PartialEq, Eq)]
pub struct BindingTypes {
    declarations: Vec<TypeDeclaration>,
    pub bindings: Vec<BindingType>,
    pub modules: Vec<ModuleBindings>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct LibraryBindingTypes {
    declarations: Vec<TypeDeclaration>,
    /// The entry file is first, followed by the files it imports.
    pub files: Vec<FileBindings>,
}

impl LibraryBindingTypes {
    pub fn type_declaration(&self, id: TypeId) -> Option<&TypeDeclaration> {
        self.declarations.get(id.0)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct FileBindings {
    pub path: PathBuf,
    pub bindings: Vec<BindingType>,
    pub modules: Vec<ModuleBindings>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct ModuleBindings {
    pub name: Box<str>,
    pub bindings: Vec<BindingType>,
    pub modules: Vec<ModuleBindings>,
}

impl BindingTypes {
    pub fn type_name(&self, id: TypeId) -> Option<&str> {
        self.type_declaration(id)
            .map(|declaration| declaration.name.as_ref())
    }

    pub fn type_declaration(&self, id: TypeId) -> Option<&TypeDeclaration> {
        self.declarations.get(id.0)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum ResolveError {
    DuplicateValue {
        name: Box<str>,
        cursor: Option<Cursor>,
    },
    UnknownValue {
        name: Box<str>,
        cursor: Option<Cursor>,
    },
    DuplicateType {
        name: Box<str>,
        cursor: Option<Cursor>,
    },
    DuplicateModule {
        name: Box<str>,
        cursor: Option<Cursor>,
    },
    DuplicateMember {
        name: Box<str>,
        cursor: Option<Cursor>,
    },
    UnknownType {
        name: Box<str>,
        cursor: Option<Cursor>,
    },
    TypeArgumentCount {
        name: Box<str>,
        expected: usize,
        actual: usize,
        cursor: Option<Cursor>,
    },
    UnknownModule {
        name: Box<str>,
        cursor: Option<Cursor>,
    },
    PrivateName {
        name: Box<str>,
        cursor: Option<Cursor>,
    },
}

impl fmt::Display for ResolveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DuplicateValue { name, .. } => write!(f, "value {name:?} is already declared"),
            Self::UnknownValue { name, .. } => write!(f, "unknown value {name:?}"),
            Self::DuplicateType { name, .. } => write!(f, "type {name:?} is already declared"),
            Self::DuplicateModule { name, .. } => write!(f, "module {name:?} is already declared"),
            Self::DuplicateMember { name, .. } => write!(f, "member {name:?} is already declared"),
            Self::UnknownType { name, .. } => write!(f, "unknown type {name:?}"),
            Self::UnknownModule { name, .. } => write!(f, "unknown module {name:?}"),
            Self::PrivateName { name, .. } => write!(f, "{name:?} is not exported"),
            Self::TypeArgumentCount {
                name,
                expected,
                actual,
                ..
            } => {
                write!(
                    f,
                    "type {name:?} expects {expected} type arguments, got {actual}"
                )
            }
        }
    }
}

impl Error for ResolveError {}

/// Resolve type names in binding declarations in a file and its inline modules.
/// Each path starts in the module containing the binding.
pub fn resolve_binding_types(module: &syntax::Module) -> Result<BindingTypes, ResolveError> {
    let mut declarations = Vec::new();
    let scope = ModuleScope::collect(module, &HashMap::new(), &mut declarations)?;
    let (bindings, modules) = resolve_module(module, &scope, &declarations, &[])?;
    Ok(BindingTypes {
        declarations,
        bindings,
        modules,
    })
}

/// Resolve binding types in an entry file and all of its imports within `root`.
/// A relative entry path is interpreted relative to `root`.
pub fn resolve_library_binding_types(
    root: &Path,
    entry: &Path,
) -> Result<LibraryBindingTypes, LibraryError> {
    let sources = source::load(root, entry)?;
    let mut declarations = Vec::new();
    let mut scopes = Vec::new();
    for source in &sources {
        scopes.push(
            ModuleScope::collect(&source.module, &source.imports, &mut declarations).map_err(
                |cause| LibraryError::Resolve {
                    path: source.path.clone(),
                    cause,
                },
            )?,
        );
    }
    let mut files = Vec::new();
    for (source, scope) in sources.iter().zip(&scopes) {
        let (bindings, modules) = resolve_module(&source.module, scope, &declarations, &scopes)
            .map_err(|cause| LibraryError::Resolve {
                path: source.path.clone(),
                cause,
            })?;
        files.push(FileBindings {
            path: source.path.clone(),
            bindings,
            modules,
        });
    }
    Ok(LibraryBindingTypes {
        declarations,
        files,
    })
}

#[derive(Default)]
struct ModuleScope<'a> {
    types: HashMap<&'a str, Visibility<TypeId>>,
    values: HashMap<&'a str, Visibility<ValueTarget<'a>>>,
    modules: HashMap<&'a str, Visibility<ModuleTarget<'a>>>,
}

struct Visibility<T> {
    target: T,
    exported: bool,
}

enum ModuleTarget<'a> {
    Inline(ModuleScope<'a>),
    File(usize),
}

impl<T> Visibility<T> {
    fn visible_from(
        &self,
        name: &syntax::Identifier,
        other_module: bool,
    ) -> Result<&T, ResolveError> {
        if other_module && !self.exported {
            return Err(ResolveError::PrivateName {
                name: name.as_str().into(),
                cursor: name.cursor,
            });
        }
        Ok(&self.target)
    }
}

impl<'a> ModuleScope<'a> {
    fn register_values(
        &mut self,
        module: &'a syntax::Module,
        next_id: &mut usize,
    ) -> Result<(), ResolveError> {
        for item in &module.items {
            let (name, target) = match &item.item {
                syntax::ModuleItem::Binding { name, .. } => {
                    let target = ValueTarget::Binding(ValueId(*next_id));
                    *next_id += 1;
                    (name, target)
                }
                syntax::ModuleItem::TypeDeclaration {
                    name,
                    parameters,
                    constructor: Some(_),
                    ..
                } => (
                    name,
                    ValueTarget::Constructor {
                        id: self.types[name.as_str()].target,
                        type_parameters: parameters.as_deref().unwrap_or_default(),
                        parameters: None,
                        tagged: is_tagged(item),
                    },
                ),
                syntax::ModuleItem::TypeDefinition {
                    name,
                    parameters,
                    constructor,
                    ..
                } => (
                    name,
                    ValueTarget::Constructor {
                        id: self.types[name.as_str()].target,
                        type_parameters: parameters.as_deref().unwrap_or_default(),
                        parameters: Some(constructor),
                        tagged: is_tagged(item),
                    },
                ),
                syntax::ModuleItem::Module { name, body } => {
                    let ModuleTarget::Inline(child) = &mut self
                        .modules
                        .get_mut(name.as_str())
                        .expect("the inline module was collected")
                        .target
                    else {
                        unreachable!("the inline module has an inline scope");
                    };
                    child.register_values(body, next_id)?;
                    continue;
                }
                _ => continue,
            };
            let std::collections::hash_map::Entry::Vacant(entry) = self.values.entry(name.as_str())
            else {
                return Err(ResolveError::DuplicateValue {
                    name: name.as_str().into(),
                    cursor: name.cursor,
                });
            };
            entry.insert(Visibility {
                target,
                exported: is_exported(item),
            });
        }
        Ok(())
    }

    fn module_at<'s>(
        &'s self,
        name: &syntax::Identifier,
        files: &'s [ModuleScope<'a>],
        origin: &Self,
    ) -> Result<&'s ModuleScope<'a>, ResolveError> {
        let module =
            self.modules
                .get(name.as_str())
                .ok_or_else(|| ResolveError::UnknownModule {
                    name: name.as_str().into(),
                    cursor: name.cursor,
                })?;
        match module.visible_from(name, !std::ptr::eq(self, origin))? {
            ModuleTarget::Inline(scope) => Ok(scope),
            ModuleTarget::File(id) => Ok(&files[*id]),
        }
    }

    fn collect(
        module: &'a syntax::Module,
        imports: &HashMap<usize, usize>,
        declarations: &mut Vec<TypeDeclaration>,
    ) -> Result<Self, ResolveError> {
        let mut scope = Self::default();
        for item in &module.items {
            let exported = is_exported(item);
            match &item.item {
                syntax::ModuleItem::TypeDeclaration {
                    name, parameters, ..
                }
                | syntax::ModuleItem::TypeDefinition {
                    name, parameters, ..
                } => {
                    if scope
                        .types
                        .insert(
                            name.as_str(),
                            Visibility {
                                target: TypeId(declarations.len()),
                                exported,
                            },
                        )
                        .is_some()
                    {
                        return Err(ResolveError::DuplicateType {
                            name: name.as_str().into(),
                            cursor: name.cursor,
                        });
                    }
                    declarations.push(TypeDeclaration {
                        name: name.as_str().into(),
                        parameter_count: parameters.as_deref().unwrap_or_default().len(),
                    });
                }
                syntax::ModuleItem::Module { name, body } => scope.insert_module(
                    name,
                    ModuleTarget::Inline(Self::collect(body, imports, declarations)?),
                    exported,
                )?,
                syntax::ModuleItem::ExternalModule { name } => {
                    if let Some(id) = name.cursor.and_then(|cursor| imports.get(&cursor.offset)) {
                        scope.insert_module(name, ModuleTarget::File(*id), exported)?;
                    }
                }
                _ => {}
            }
        }
        Ok(scope)
    }

    fn insert_module(
        &mut self,
        name: &'a syntax::Identifier,
        target: ModuleTarget<'a>,
        exported: bool,
    ) -> Result<(), ResolveError> {
        if self
            .modules
            .insert(name.as_str(), Visibility { target, exported })
            .is_some()
        {
            Err(ResolveError::DuplicateModule {
                name: name.as_str().into(),
                cursor: name.cursor,
            })
        } else {
            Ok(())
        }
    }
}

fn is_exported<T>(item: &syntax::Attributed<T>) -> bool {
    item.attributes
        .iter()
        .any(|attr| attr.name.as_str() == "export" && attr.argument.is_none())
}

fn is_tagged<T>(item: &syntax::Attributed<T>) -> bool {
    item.attributes
        .iter()
        .any(|attr| attr.name.as_str() == "tag" && attr.argument.is_none())
}

fn resolve_module(
    module: &syntax::Module,
    scope: &ModuleScope<'_>,
    declarations: &[TypeDeclaration],
    file_scopes: &[ModuleScope<'_>],
) -> Result<(Vec<BindingType>, Vec<ModuleBindings>), ResolveError> {
    let mut bindings = Vec::new();
    let mut modules = Vec::new();
    for item in &module.items {
        match &item.item {
            syntax::ModuleItem::Binding {
                name,
                parameters,
                body: syntax::BindingBody::Declaration(ty),
            } => bindings.push(BindingType {
                name: name.as_str().into(),
                ty: resolve_type(
                    ty,
                    parameters.as_deref().unwrap_or_default(),
                    scope,
                    declarations,
                    file_scopes,
                )?,
            }),
            syntax::ModuleItem::Module { name, body } => {
                let ModuleTarget::Inline(child) = &scope.modules[name.as_str()].target else {
                    unreachable!("an inline module has an inline scope");
                };
                let (bindings, children) = resolve_module(body, child, declarations, file_scopes)?;
                modules.push(ModuleBindings {
                    name: name.as_str().into(),
                    bindings,
                    modules: children,
                });
            }
            _ => {}
        }
    }
    Ok((bindings, modules))
}

fn resolve_type(
    ty: &syntax::Type,
    parameters: &[syntax::TypeParameter],
    scope: &ModuleScope<'_>,
    declarations: &[TypeDeclaration],
    file_scopes: &[ModuleScope<'_>],
) -> Result<Type, ResolveError> {
    resolve_type_with(
        ty,
        &|name| parameters.iter().position(|p| p.name.as_str() == name),
        scope,
        declarations,
        file_scopes,
    )
}

fn resolve_type_with(
    ty: &syntax::Type,
    parameter: &impl Fn(&str) -> Option<usize>,
    scope: &ModuleScope<'_>,
    declarations: &[TypeDeclaration],
    file_scopes: &[ModuleScope<'_>],
) -> Result<Type, ResolveError> {
    let resolve = |ty| resolve_type_with(ty, parameter, scope, declarations, file_scopes);
    Ok(match ty {
        syntax::Type::Named(named) => {
            let (name, path) = named
                .name
                .as_slice()
                .split_last()
                .expect("a name has at least one identifier");
            let mut target_scope = scope;
            for part in path {
                target_scope = target_scope.module_at(part, file_scopes, scope)?;
            }
            let (target, expected) = if path.is_empty()
                && let Some(index) = parameter(name.as_str())
            {
                (TypeTarget::Parameter(index), 0)
            } else if let Some(entry) = target_scope.types.get(name.as_str()) {
                let id = entry.visible_from(name, !std::ptr::eq(scope, target_scope))?;
                (
                    TypeTarget::Declaration(*id),
                    declarations[id.0].parameter_count,
                )
            } else {
                return Err(ResolveError::UnknownType {
                    name: name.as_str().into(),
                    cursor: name.cursor,
                });
            };
            let arguments = named.arguments.as_deref().unwrap_or_default();
            if arguments.len() != expected {
                return Err(ResolveError::TypeArgumentCount {
                    name: name.as_str().into(),
                    expected,
                    actual: arguments.len(),
                    cursor: name.cursor,
                });
            }
            Type::Named {
                target,
                arguments: arguments.iter().map(resolve).collect::<Result<_, _>>()?,
            }
        }
        syntax::Type::Group(ty) => resolve(ty)?,
        syntax::Type::Array(ty) => Type::Array(Box::new(resolve(ty)?)),
        syntax::Type::Function { parameters, result } => Type::Function {
            parameters: parameters
                .iter()
                .map(|param| resolve(&param.item))
                .collect::<Result<_, _>>()?,
            result: Box::new(resolve(result)?),
        },
        syntax::Type::Union(alternatives) => {
            Type::Union(alternatives.iter().map(resolve).collect::<Result<_, _>>()?)
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse_from_str;

    #[test]
    fn a_binding_type_points_to_its_declaration() {
        let syntax = parse_from_str("width: Width\ntype Width: {}").unwrap();
        let module = resolve_binding_types(&syntax).unwrap();
        assert_eq!(
            module.bindings,
            vec![BindingType {
                name: "width".into(),
                ty: Type::Named {
                    target: TypeTarget::Declaration(TypeId(0)),
                    arguments: vec![],
                },
            }]
        );
        assert_eq!(module.type_name(TypeId(0)), Some("Width"));
    }

    #[test]
    fn a_qualified_type_resolves_through_nested_inline_modules() {
        let syntax = parse_from_str(
            "type Width: {}
             value: controls.layout.Width
             module controls {
                 @export module layout {
                     @export type Width: {}
                     local: Width
                 }
             }",
        )
        .unwrap();
        let module = resolve_binding_types(&syntax).unwrap();
        let width = || Type::Named {
            target: TypeTarget::Declaration(TypeId(1)),
            arguments: vec![],
        };
        assert_eq!(
            module.bindings,
            vec![BindingType {
                name: "value".into(),
                ty: width()
            }]
        );
        assert_eq!(
            module.modules,
            vec![ModuleBindings {
                name: "controls".into(),
                bindings: vec![],
                modules: vec![ModuleBindings {
                    name: "layout".into(),
                    bindings: vec![BindingType {
                        name: "local".into(),
                        ty: width()
                    }],
                    modules: vec![],
                }],
            }]
        );
    }

    #[test]
    fn qualified_types_require_exports_at_nested_module_boundaries() {
        for (declarations, private) in [
            (
                "module controls { module layout { @export type Width: {} } }",
                "layout",
            ),
            (
                "module controls { @export module layout { type Width: {} } }",
                "Width",
            ),
        ] {
            let syntax =
                parse_from_str(&format!("{declarations} value: controls.layout.Width")).unwrap();
            assert!(matches!(
                resolve_binding_types(&syntax),
                Err(ResolveError::PrivateName { name, .. }) if name.as_ref() == private
            ));
        }
    }

    #[test]
    fn a_missing_qualifier_is_reported_at_that_segment() {
        let prefix = "module controls {}\nvalue: controls.";
        let syntax = parse_from_str(&format!("{prefix}layout.Width")).unwrap();
        assert_eq!(
            resolve_binding_types(&syntax),
            Err(ResolveError::UnknownModule {
                name: "layout".into(),
                cursor: Some(Cursor::default().advanced(prefix.chars())),
            })
        );
    }

    #[test]
    fn a_missing_type_in_an_inline_module_is_reported_at_the_type_name() {
        let prefix = "module controls {}\nvalue: controls.";
        let syntax = parse_from_str(&format!("{prefix}Width")).unwrap();
        assert_eq!(
            resolve_binding_types(&syntax),
            Err(ResolveError::UnknownType {
                name: "Width".into(),
                cursor: Some(Cursor::default().advanced(prefix.chars())),
            })
        );
    }

    #[test]
    fn a_generic_type_accepts_the_declared_number_of_arguments() {
        let syntax = parse_from_str("type Width: {}\ntype Box<T>: {}\nvalue: Box<Width>").unwrap();
        let module = resolve_binding_types(&syntax).unwrap();
        assert_eq!(
            module.type_declaration(TypeId(1)),
            Some(&TypeDeclaration {
                name: "Box".into(),
                parameter_count: 1
            })
        );
        assert_eq!(
            module.bindings,
            vec![BindingType {
                name: "value".into(),
                ty: Type::Named {
                    target: TypeTarget::Declaration(TypeId(1)),
                    arguments: vec![Type::Named {
                        target: TypeTarget::Declaration(TypeId(0)),
                        arguments: vec![],
                    }],
                },
            }]
        );
    }

    #[test]
    fn a_type_reference_reports_missing_or_extra_arguments() {
        let prefix = "type Width: {}\ntype Box<T> = [] {}\nvalue: ";
        for (reference, actual) in [("Box", 0), ("Box<Width, Width>", 2)] {
            let syntax = parse_from_str(&format!("{prefix}{reference}")).unwrap();
            assert_eq!(
                resolve_binding_types(&syntax),
                Err(ResolveError::TypeArgumentCount {
                    name: "Box".into(),
                    expected: 1,
                    actual,
                    cursor: Some(Cursor::default().advanced(prefix.chars())),
                })
            );
        }
    }

    #[test]
    fn a_type_parameter_cannot_take_type_arguments() {
        let prefix = "type Width: {}\nvalue<T>: ";
        let syntax = parse_from_str(&format!("{prefix}T<Width>")).unwrap();
        assert_eq!(
            resolve_binding_types(&syntax),
            Err(ResolveError::TypeArgumentCount {
                name: "T".into(),
                expected: 0,
                actual: 1,
                cursor: Some(Cursor::default().advanced(prefix.chars())),
            })
        );
    }

    #[test]
    fn an_unknown_type_is_reported_at_the_reference() {
        let syntax = parse_from_str("width: Width").unwrap();
        assert_eq!(
            resolve_binding_types(&syntax),
            Err(ResolveError::UnknownType {
                name: "Width".into(),
                cursor: Some(Cursor::default().advanced("width: ".chars())),
            })
        );
    }

    #[test]
    fn a_duplicate_type_is_reported_at_the_second_declaration() {
        let syntax = parse_from_str("type Width: {}\ntype Width: {}").unwrap();
        assert_eq!(
            resolve_binding_types(&syntax),
            Err(ResolveError::DuplicateType {
                name: "Width".into(),
                cursor: Some(Cursor::default().advanced("type Width: {}\ntype ".chars())),
            })
        );
    }
}
