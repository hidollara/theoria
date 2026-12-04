//! Name resolution for Oria syntax.

mod check;
mod values;

use self::values::ValueTarget;
use crate::{Cursor, syntax};
use std::{collections::HashMap, error::Error, fmt};

pub use self::check::{
    CheckError, CheckWarning, CheckedBinding, CheckedBindingBody, CheckedBindings, CheckedLibrary,
    CheckedTypeDefinition, ExprKind, LibraryDiagnostic, LocalBinding, MatchType, MemberDeclaration,
    MemberId, TypedExpr, check_bindings, check_bindings_all, check_library,
};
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
    /// A type computed by a match whose inputs depend on type parameters.
    Match(Box<MatchType>),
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

#[derive(Clone, Debug, PartialEq, Eq)]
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
    UnresolvedTypeArgument {
        cursor: Cursor,
    },
    ModuleReference {
        cursor: Option<Cursor>,
    },
    Unsupported {
        construct: &'static str,
        cursor: Option<Cursor>,
    },
}

impl fmt::Display for ResolveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DuplicateValue { name, .. } => write!(f, "value {name:?} is already declared"),
            Self::UnknownValue { name, .. } => write!(f, "unknown value {name:?}"),
            Self::DuplicateType { name, .. } => write!(f, "type {name:?} is already declared"),
            Self::DuplicateMember { name, .. } => write!(f, "member {name:?} is already declared"),
            Self::UnknownType { name, .. } => write!(f, "unknown type {name:?}"),
            Self::UnresolvedTypeArgument { .. } => {
                f.write_str("cannot infer a type argument in a type annotation")
            }
            Self::ModuleReference { .. } => f.write_str("module references are not supported yet"),
            Self::Unsupported { construct, .. } => {
                write!(f, "{construct} are not supported yet")
            }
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

/// Resolve type names in the bindings of a single module.
pub fn resolve_binding_types(module: &syntax::Module) -> Result<BindingTypes, ResolveError> {
    let mut declarations = Vec::new();
    let scope = ModuleScope::collect(module, &mut declarations)?;
    let mut bindings = Vec::new();
    for item in &module.items {
        if let syntax::ModuleItem::Binding {
            name,
            parameters,
            body: syntax::BindingBody::Declaration(ty),
        } = &item.item
        {
            bindings.push(BindingType {
                name: name.as_str().into(),
                ty: resolve_type(
                    ty,
                    parameters.as_deref().unwrap_or_default(),
                    &scope,
                    &declarations,
                )?,
            });
        }
    }
    Ok(BindingTypes {
        declarations,
        bindings,
    })
}

#[derive(Default)]
struct ModuleScope<'a> {
    module: usize,
    types: HashMap<&'a str, TypeId>,
    values: HashMap<&'a str, ValueTarget<'a>>,
    type_errors: HashMap<&'a str, ResolveError>,
    value_errors: HashMap<&'a str, ResolveError>,
    module_errors: HashMap<&'a str, ResolveError>,
}

impl<'a> ModuleScope<'a> {
    fn register_values(
        &mut self,
        module: &'a syntax::Module,
        next_id: &mut usize,
        errors: &mut Vec<ResolveError>,
    ) {
        for item in &module.items {
            let (name, target) = match &item.item {
                syntax::ModuleItem::Binding { name, .. } => {
                    let target = ValueTarget::Binding(ValueId(*next_id));
                    (name, target)
                }
                syntax::ModuleItem::TypeDeclaration {
                    name,
                    parameters,
                    constructor: Some(_),
                    ..
                }
                | syntax::ModuleItem::TypeDefinition {
                    name, parameters, ..
                } => {
                    if let Some(error) = self.type_errors.get(name.as_str()) {
                        self.value_errors
                            .entry(name.as_str())
                            .or_insert_with(|| error.clone());
                        continue;
                    }
                    (
                        name,
                        ValueTarget::Constructor(
                            self.types[name.as_str()],
                            parameters.as_deref().unwrap_or_default(),
                        ),
                    )
                }
                _ => continue,
            };
            let std::collections::hash_map::Entry::Vacant(entry) = self.values.entry(name.as_str())
            else {
                if let std::collections::hash_map::Entry::Vacant(entry) =
                    self.value_errors.entry(name.as_str())
                {
                    let error = ResolveError::DuplicateValue {
                        name: name.as_str().into(),
                        cursor: name.cursor,
                    };
                    entry.insert(error.clone());
                    errors.push(error);
                }
                continue;
            };
            if matches!(target, ValueTarget::Binding(_)) {
                *next_id += 1;
            }
            entry.insert(target);
        }
    }

    fn collect(
        module: &'a syntax::Module,
        declarations: &mut Vec<TypeDeclaration>,
    ) -> Result<Self, ResolveError> {
        let mut errors = Vec::new();
        let scope = Self::collect_all(module, declarations, &mut errors);
        errors.into_iter().next().map_or(Ok(scope), Err)
    }

    fn collect_all(
        module: &'a syntax::Module,
        declarations: &mut Vec<TypeDeclaration>,
        errors: &mut Vec<ResolveError>,
    ) -> Self {
        let mut scope = Self::default();
        for item in &module.items {
            let (construct, cursor) = match &item.item {
                syntax::ModuleItem::TypeDeclaration {
                    name, parameters, ..
                }
                | syntax::ModuleItem::TypeDefinition {
                    name, parameters, ..
                } => {
                    let std::collections::hash_map::Entry::Vacant(entry) =
                        scope.types.entry(name.as_str())
                    else {
                        if let std::collections::hash_map::Entry::Vacant(entry) =
                            scope.type_errors.entry(name.as_str())
                        {
                            let error = ResolveError::DuplicateType {
                                name: name.as_str().into(),
                                cursor: name.cursor,
                            };
                            entry.insert(error.clone());
                            errors.push(error);
                        }
                        continue;
                    };
                    entry.insert(TypeId(declarations.len()));
                    declarations.push(TypeDeclaration {
                        name: name.as_str().into(),
                        parameter_count: parameters.as_deref().unwrap_or_default().len(),
                    });
                    continue;
                }
                syntax::ModuleItem::Module { name, .. }
                | syntax::ModuleItem::ExternalModule { name } => {
                    let error = ResolveError::Unsupported {
                        construct: "module declarations",
                        cursor: name.cursor,
                    };
                    scope
                        .module_errors
                        .entry(name.as_str())
                        .or_insert_with(|| error.clone());
                    errors.push(error);
                    continue;
                }
                syntax::ModuleItem::Contract { name, .. } => ("contracts", name.cursor),
                syntax::ModuleItem::Impl { contract, .. } => (
                    "contract implementations",
                    contract
                        .name
                        .as_slice()
                        .first()
                        .and_then(|name| name.cursor),
                ),
                syntax::ModuleItem::Alias { name, .. } => ("aliases", name.cursor),
                syntax::ModuleItem::Binding { .. } => continue,
            };
            errors.push(ResolveError::Unsupported { construct, cursor });
        }
        scope
    }
}

fn resolve_type(
    ty: &syntax::Type,
    parameters: &[syntax::TypeParameter],
    scope: &ModuleScope<'_>,
    declarations: &[TypeDeclaration],
) -> Result<Type, ResolveError> {
    resolve_type_with(
        ty,
        &|name| parameters.iter().position(|p| p.name.as_str() == name),
        scope,
        declarations,
    )
}

fn resolve_type_with(
    ty: &syntax::Type,
    parameter: &impl Fn(&str) -> Option<usize>,
    scope: &ModuleScope<'_>,
    declarations: &[TypeDeclaration],
) -> Result<Type, ResolveError> {
    let resolve = |ty| resolve_type_with(ty, parameter, scope, declarations);
    Ok(match ty {
        syntax::Type::Named(named) => {
            let (name, path) = named
                .name
                .as_slice()
                .split_last()
                .expect("a name has at least one identifier");
            if let Some(first) = path.first() {
                if let Some(error) = scope.module_errors.get(first.as_str()) {
                    return Err(error.clone());
                }
                return Err(ResolveError::ModuleReference {
                    cursor: first.cursor,
                });
            }
            let (target, expected) = if let Some(index) = parameter(name.as_str()) {
                (TypeTarget::Parameter(index), 0)
            } else if let Some(error) = scope.type_errors.get(name.as_str()) {
                return Err(error.clone());
            } else if let Some(id) = scope.types.get(name.as_str()) {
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
                arguments: arguments
                    .iter()
                    .map(|argument| match argument {
                        syntax::TypeArgument::Type(ty) => resolve(ty),
                        syntax::TypeArgument::Bottom => Ok(Type::Union(vec![])),
                        syntax::TypeArgument::Infer(cursor) => {
                            Err(ResolveError::UnresolvedTypeArgument { cursor: *cursor })
                        }
                    })
                    .collect::<Result<_, _>>()?,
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
    fn bottom_is_a_type_argument_in_a_type_annotation() {
        let module = parse_from_str("type Box<T>: {} value: Box<!>").unwrap();
        assert_eq!(
            resolve_binding_types(&module).unwrap().bindings,
            vec![BindingType {
                name: "value".into(),
                ty: Type::Named {
                    target: TypeTarget::Declaration(TypeId(0)),
                    arguments: vec![Type::Union(vec![])],
                },
            }]
        );
    }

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
    fn a_qualified_type_reports_an_unsupported_module_reference() {
        let syntax = parse_from_str("value: ui.Width").unwrap();
        assert!(matches!(
            resolve_binding_types(&syntax),
            Err(ResolveError::ModuleReference { .. })
        ));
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
