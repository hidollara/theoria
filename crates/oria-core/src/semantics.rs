//! Name resolution for Oria syntax.

use crate::{Cursor, syntax};
use std::{collections::HashMap, error::Error, fmt};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TypeId(usize);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TypeTarget {
    Declaration(TypeId),
    /// Position in the binding's type parameter list.
    Parameter(usize),
}

#[derive(Debug, PartialEq, Eq)]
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
pub struct BindingTypes {
    type_names: Vec<Box<str>>,
    pub bindings: Vec<BindingType>,
}

impl BindingTypes {
    pub fn type_name(&self, id: TypeId) -> Option<&str> {
        self.type_names.get(id.0).map(Box::as_ref)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum ResolveError {
    DuplicateType {
        name: Box<str>,
        cursor: Option<Cursor>,
    },
    UnknownType {
        name: Box<str>,
        cursor: Option<Cursor>,
    },
    QualifiedType {
        cursor: Option<Cursor>,
    },
}

impl fmt::Display for ResolveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DuplicateType { name, .. } => write!(f, "type {name:?} is already declared"),
            Self::UnknownType { name, .. } => write!(f, "unknown type {name:?}"),
            Self::QualifiedType { .. } => {
                f.write_str("qualified type resolution is not supported yet")
            }
        }
    }
}

impl Error for ResolveError {}

/// Resolve type names in top-level binding declarations in one module.
pub fn resolve_binding_types(module: &syntax::Module) -> Result<BindingTypes, ResolveError> {
    let mut names = HashMap::new();
    let mut type_names = Vec::new();
    for item in &module.items {
        if let syntax::ModuleItem::TypeDeclaration { name, .. }
        | syntax::ModuleItem::TypeDefinition { name, .. } = &item.item
        {
            if names
                .insert(name.as_str(), TypeId(type_names.len()))
                .is_some()
            {
                return Err(ResolveError::DuplicateType {
                    name: name.as_str().into(),
                    cursor: name.cursor,
                });
            }
            type_names.push(name.as_str().into());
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
                ty: resolve_type(ty, parameters.as_deref().unwrap_or_default(), &names)?,
            });
        }
    }
    Ok(BindingTypes {
        type_names,
        bindings,
    })
}

fn resolve_type(
    ty: &syntax::Type,
    parameters: &[syntax::TypeParameter],
    names: &HashMap<&str, TypeId>,
) -> Result<Type, ResolveError> {
    let resolve = |ty| resolve_type(ty, parameters, names);
    Ok(match ty {
        syntax::Type::Named(named) => {
            let [name] = named.name.as_slice() else {
                return Err(ResolveError::QualifiedType {
                    cursor: named.name.as_slice()[0].cursor,
                });
            };
            let target = if let Some(index) = parameters
                .iter()
                .position(|p| p.name.as_str() == name.as_str())
            {
                TypeTarget::Parameter(index)
            } else if let Some(id) = names.get(name.as_str()) {
                TypeTarget::Declaration(*id)
            } else {
                return Err(ResolveError::UnknownType {
                    name: name.as_str().into(),
                    cursor: name.cursor,
                });
            };
            Type::Named {
                target,
                arguments: named
                    .arguments
                    .iter()
                    .flatten()
                    .map(resolve)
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
