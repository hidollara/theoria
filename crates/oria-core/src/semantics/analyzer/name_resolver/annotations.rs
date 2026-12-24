use super::{ModuleScope, ResolveError, TypeBody};
use crate::semantics::{BindingType, BindingTypes, Type, TypeDeclaration, TypeTarget};
use crate::{Cursor, syntax};

/// Resolve type names in the bindings of a single module.
pub fn resolve_binding_types(module: &syntax::Module) -> Result<BindingTypes, ResolveError> {
    let mut declarations = Vec::new();
    let mut errors = Vec::new();
    let scope = ModuleScope::collect_names(module, &mut declarations, &mut 0, &mut 0, &mut errors);
    if let Some(error) = errors.into_iter().next() {
        return Err(error);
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
                    &scope,
                    &declarations,
                )?,
            });
        }
    }
    Ok(BindingTypes::new(declarations, bindings))
}

pub(crate) struct TypeScope<'a, 's, 'p> {
    pub(crate) scope: &'s ModuleScope<'a>,
    pub(crate) declarations: &'s [TypeDeclaration],
    pub(crate) parameters: &'p [&'a syntax::TypeParameter],
}

impl TypeScope<'_, '_, '_> {
    pub(in crate::semantics::analyzer) fn record_alias_use(
        &self,
        alias: &super::AliasApplication<'_>,
        inputs: Vec<Type>,
        cursor: Option<Cursor>,
    ) {
        self.scope
            .record_alias_use(alias, inputs, self.parameters.iter().copied(), cursor);
    }

    pub(crate) fn resolve_annotation(&self, ty: &syntax::Type) -> Result<Type, ResolveError> {
        resolve_type_with(ty, self.parameters, self.scope, self.declarations)
    }

    pub(crate) fn lambda_annotations(
        &self,
        lambda: &syntax::Lambda,
    ) -> Result<Vec<Option<Type>>, ResolveError> {
        lambda
            .parameters
            .iter()
            .map(|parameter| {
                parameter
                    .item
                    .ty
                    .as_ref()
                    .map(|ty| self.resolve_annotation(ty))
                    .transpose()
            })
            .collect()
    }
    pub(crate) fn explicit_type_arguments(
        &self,
        name: &syntax::Identifier,
        arguments: Option<&[syntax::TypeArgument]>,
        count: usize,
        cursor: Option<Cursor>,
    ) -> Result<Option<Vec<Option<Type>>>, ResolveError> {
        let Some(explicit) = arguments else {
            return Ok(None);
        };
        if explicit.len() != count {
            return Err(ResolveError::TypeArgumentCount {
                name: name.as_str().into(),
                expected: count,
                actual: explicit.len(),
                cursor,
            });
        }
        explicit
            .iter()
            .map(|argument| match argument {
                syntax::TypeArgument::Type(ty) => self.resolve_annotation(ty).map(Some),
                syntax::TypeArgument::Bottom => Ok(Some(Type::Union(vec![]))),
                syntax::TypeArgument::Infer(_) => Ok(None),
            })
            .collect::<Result<_, _>>()
            .map(Some)
    }

    pub(crate) fn constructor_annotations(
        &self,
        body: TypeBody<'_>,
    ) -> Result<Vec<Option<Type>>, ResolveError> {
        body.constructor
            .iter()
            .map(|parameter| {
                parameter
                    .item
                    .ty
                    .as_ref()
                    .map(|ty| resolve_type(ty, body.type_parameters, self.scope, self.declarations))
                    .transpose()
            })
            .collect()
    }
}

pub(super) fn resolve_type(
    ty: &syntax::Type,
    parameters: &[syntax::TypeParameter],
    scope: &ModuleScope<'_>,
    declarations: &[TypeDeclaration],
) -> Result<Type, ResolveError> {
    resolve_type_with(
        ty,
        &parameters.iter().collect::<Vec<_>>(),
        scope,
        declarations,
    )
}

pub(super) fn resolve_type_with(
    ty: &syntax::Type,
    parameters: &[&syntax::TypeParameter],
    scope: &ModuleScope<'_>,
    declarations: &[TypeDeclaration],
) -> Result<Type, ResolveError> {
    let resolve = |ty| resolve_type_with(ty, parameters, scope, declarations);
    Ok(match ty {
        syntax::Type::Named(named) => {
            let (name, path) = named
                .name
                .as_slice()
                .split_last()
                .expect("a name has at least one identifier");
            let target_scope = scope.module_path(path)?;
            let type_parameter = if path.is_empty() {
                parameters
                    .iter()
                    .rposition(|p| p.name.as_str() == name.as_str())
            } else {
                None
            };
            let (target, expected) = if let Some(index) = type_parameter {
                (TypeTarget::Parameter(index), 0)
            } else if let Some(error) = target_scope.type_errors.get(name.as_str()) {
                return Err(error.clone());
            } else if let Some(id) = target_scope.types.get(name.as_str()) {
                if !path.is_empty() {
                    target_scope.require_type_export(name)?;
                }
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
            let alias = type_parameter
                .is_none()
                .then(|| target_scope.alias_applications.get(name.as_str()))
                .flatten();
            if let Some(alias) = alias {
                alias.check_target_arity(name, expected)?;
            }
            let expected = alias.map_or(expected, |a| a.parameters.len());
            if arguments.len() != expected {
                return Err(ResolveError::TypeArgumentCount {
                    name: name.as_str().into(),
                    expected,
                    actual: arguments.len(),
                    cursor: name.cursor,
                });
            }
            let arguments = arguments
                .iter()
                .map(|argument| match argument {
                    syntax::TypeArgument::Type(ty) => resolve(ty),
                    syntax::TypeArgument::Bottom => Ok(Type::Union(vec![])),
                    syntax::TypeArgument::Infer(cursor) => {
                        Err(ResolveError::UnresolvedTypeArgument { cursor: *cursor })
                    }
                })
                .collect::<Result<Vec<_>, _>>()?;
            let arguments = if let Some(alias) = alias {
                let expanded = alias.expand(name, &arguments)?;
                scope.record_alias_use(alias, arguments, parameters.iter().copied(), name.cursor);
                expanded
            } else {
                arguments
            };
            Type::Named { target, arguments }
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
    use crate::{parse_from_str, semantics::TypeId};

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
    fn a_qualified_type_reports_an_unresolved_module_reference() {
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
                parameter_count: 1,
                bounds: vec![],
                has_literal_parser: false,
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
