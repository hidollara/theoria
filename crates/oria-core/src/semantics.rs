//! Name resolution for Oria syntax.

mod check;
mod values;

use crate::{Cursor, syntax};
use std::{collections::HashMap, error::Error, fmt};

pub use self::check::{
    CheckError, CheckedBinding, CheckedBindingBody, CheckedBindings, ExprKind, TypedExpr,
    check_bindings,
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
    QualifiedType {
        cursor: Option<Cursor>,
    },
}

impl fmt::Display for ResolveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DuplicateValue { name, .. } => write!(f, "value {name:?} is already declared"),
            Self::UnknownValue { name, .. } => write!(f, "unknown value {name:?}"),
            Self::DuplicateType { name, .. } => write!(f, "type {name:?} is already declared"),
            Self::UnknownType { name, .. } => write!(f, "unknown type {name:?}"),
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
            Self::QualifiedType { .. } => {
                f.write_str("qualified type resolution is not supported yet")
            }
        }
    }
}

impl Error for ResolveError {}

/// Resolve type names in top-level binding declarations in one module.
pub fn resolve_binding_types(module: &syntax::Module) -> Result<BindingTypes, ResolveError> {
    let (types, _) = resolve_binding_types_and_scope(module)?;
    Ok(types)
}

type ModuleScope<'a> = HashMap<&'a str, TypeId>;

fn resolve_binding_types_and_scope(
    module: &syntax::Module,
) -> Result<(BindingTypes, ModuleScope<'_>), ResolveError> {
    let mut names = HashMap::new();
    let mut declarations = Vec::new();
    for item in &module.items {
        if let syntax::ModuleItem::TypeDeclaration {
            name, parameters, ..
        }
        | syntax::ModuleItem::TypeDefinition {
            name, parameters, ..
        } = &item.item
        {
            if names
                .insert(name.as_str(), TypeId(declarations.len()))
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
    }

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
                    &names,
                    &declarations,
                )?,
            });
        }
    }
    Ok((
        BindingTypes {
            declarations,
            bindings,
        },
        names,
    ))
}

fn resolve_type(
    ty: &syntax::Type,
    parameters: &[syntax::TypeParameter],
    names: &HashMap<&str, TypeId>,
    declarations: &[TypeDeclaration],
) -> Result<Type, ResolveError> {
    let resolve = |ty| resolve_type(ty, parameters, names, declarations);
    Ok(match ty {
        syntax::Type::Named(named) => {
            let [name] = named.name.as_slice() else {
                return Err(ResolveError::QualifiedType {
                    cursor: named.name.as_slice()[0].cursor,
                });
            };
            let (target, expected) = if let Some(index) = parameters
                .iter()
                .position(|p| p.name.as_str() == name.as_str())
            {
                (TypeTarget::Parameter(index), 0)
            } else if let Some(id) = names.get(name.as_str()) {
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
