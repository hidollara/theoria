use super::{ModuleScope, ResolveError, resolve_type, resolve_type_with};
use crate::semantics::typed::MemberDeclaration;
use crate::semantics::types::{Type, TypeDeclaration, TypeId};
use crate::semantics::values::{ValueId, ValueTarget, resolve_definition, resolve_type_body};
use crate::{Cursor, syntax};
use std::{
    collections::{HashMap, HashSet},
    ptr,
};

pub(crate) struct ResolvedBinding<'a> {
    pub(crate) name: &'a syntax::Identifier,
    pub(crate) parameters: &'a [syntax::TypeParameter],
    pub(crate) body: ResolvedBindingBody<'a>,
}

pub(crate) enum ResolvedBindingBody<'a> {
    Declaration(Type),
    Definition(&'a syntax::Expr),
    Failed(usize),
}

pub(crate) enum ResolvedType<'a, 's> {
    Declaration {
        constructor: Option<Vec<Type>>,
        members: Vec<MemberDeclaration>,
    },
    Definition(TypeBody<'a, 's>),
    Failed(usize),
}

#[derive(Clone, Copy)]
pub(crate) struct TypeBody<'a, 's> {
    pub(crate) name: &'a syntax::Identifier,
    pub(crate) type_parameters: &'a [syntax::TypeParameter],
    pub(crate) constructor: &'a [syntax::Attributed<syntax::Parameter>],
    pub(crate) bindings: &'a [syntax::Attributed<syntax::BindingDefinition>],
    pub(crate) scope: &'s ModuleScope<'a>,
}

pub(crate) struct Declarations<'a> {
    pub(crate) types: Vec<TypeDeclaration>,
    scope: ModuleScope<'a>,
    next_id: usize,
}

pub(crate) struct ResolvedDefinitions<'a, 's> {
    pub(crate) declarations: &'s [TypeDeclaration],
    pub(crate) scope: &'s ModuleScope<'a>,
    pub(crate) bindings: Vec<ResolvedBinding<'a>>,
    pub(crate) members: Vec<Option<ResolvedType<'a, 's>>>,
    pub(crate) targets: ValueTargets<'a>,
    pub(crate) dependencies: Vec<Vec<ValueId>>,
    pub(crate) constructor_ids_start: usize,
    pub(crate) errors: Vec<ResolveError>,
}

pub(crate) struct ValueTargets<'a>(HashMap<*const syntax::Identifier, ValueTarget<'a>>);

impl<'a> ValueTargets<'a> {
    pub(crate) fn get(&self, name: &syntax::Identifier) -> Option<ValueTarget<'a>> {
        self.0.get(&ptr::from_ref(name)).copied()
    }

    pub(crate) fn local_id(&self, name: &syntax::Identifier) -> ValueId {
        let Some(ValueTarget::Binding(id)) = self.get(name) else {
            unreachable!("a local declaration has a binding target");
        };
        id
    }
}

pub(crate) fn constructor_id(start: usize, owner: TypeId) -> ValueId {
    ValueId(start + owner.0)
}

pub(crate) fn register_declarations<'a>(
    root: &'a syntax::Module,
) -> (Declarations<'a>, Vec<ResolveError>) {
    let mut declarations = Vec::new();
    let mut next_id = 0;
    let mut errors = Vec::new();
    let mut scope = ModuleScope::collect_all(root, &mut declarations, &mut errors);
    scope.register_values(root, &mut next_id, &mut errors);
    (
        Declarations {
            types: declarations,
            scope,
            next_id,
        },
        errors,
    )
}

pub(crate) fn resolve_definitions<'a, 's>(
    root: &'a syntax::Module,
    declarations: &'s Declarations<'a>,
    mut errors: Vec<ResolveError>,
) -> ResolvedDefinitions<'a, 's> {
    let mut next_id = declarations.next_id;
    let mut bindings = Vec::new();
    let mut members: Vec<_> = (0..declarations.types.len()).map(|_| None).collect();
    collect_bindings(
        root,
        &declarations.scope,
        &declarations.types,
        &mut bindings,
        &mut members,
        &mut errors,
    );
    let mut value_targets = HashMap::new();
    for member in members.iter_mut().flatten() {
        let ResolvedType::Definition(body) = member else {
            continue;
        };
        if let Err(error) = resolve_type_body(
            body.constructor,
            body.bindings,
            body.scope,
            &mut next_id,
            |name, target| {
                value_targets.insert(ptr::from_ref(name), target);
            },
        ) {
            *member = ResolvedType::Failed(record_resolve_failure(&mut errors, error));
        }
    }
    let binding_count = bindings.len();
    let mut dependencies = vec![Vec::new(); binding_count];
    for (binding, dependencies) in bindings.iter_mut().zip(&mut dependencies) {
        let ResolvedBindingBody::Definition(expr) = binding.body else {
            continue;
        };
        if let Err(error) =
            resolve_definition(expr, &declarations.scope, &mut next_id, |name, target| {
                value_targets.insert(ptr::from_ref(name), target);
                if let ValueTarget::Binding(id) = target
                    && id.0 < binding_count
                    && !dependencies.contains(&id)
                {
                    dependencies.push(id);
                }
            })
        {
            binding.body = ResolvedBindingBody::Failed(record_resolve_failure(&mut errors, error));
        }
    }
    ResolvedDefinitions {
        declarations: &declarations.types,
        scope: &declarations.scope,
        bindings,
        members,
        targets: ValueTargets(value_targets),
        dependencies,
        constructor_ids_start: next_id,
        errors,
    }
}

fn collect_bindings<'a, 's>(
    module: &'a syntax::Module,
    scope: &'s ModuleScope<'a>,

    declarations: &[TypeDeclaration],
    bindings: &mut Vec<ResolvedBinding<'a>>,
    members: &mut [Option<ResolvedType<'a, 's>>],
    errors: &mut Vec<ResolveError>,
) {
    for item in &module.items {
        match &item.item {
            syntax::ModuleItem::TypeDeclaration {
                name,
                parameters,
                constructor,
                members: declared,
            } => {
                let id = scope.types[name.as_str()];
                if skip_type_declaration(scope, name, &mut members[id.0], errors) {
                    continue;
                }
                let parameters = parameters.as_deref().unwrap_or_default();
                let declared = (|| {
                    Ok(ResolvedType::Declaration {
                        constructor: constructor
                            .as_ref()
                            .map(|inputs| {
                                inputs
                                    .iter()
                                    .map(|input| {
                                        resolve_type(&input.item, parameters, scope, declarations)
                                    })
                                    .collect::<Result<Vec<_>, _>>()
                            })
                            .transpose()?,
                        members: collect_members(parameters, declared, scope, declarations)?,
                    })
                })();
                members[id.0] = Some(match declared {
                    Ok(declared) => declared,
                    Err(error) => ResolvedType::Failed(record_resolve_failure(errors, error)),
                });
            }
            syntax::ModuleItem::TypeDefinition {
                name,
                parameters,
                constructor,
                bindings,
            } => {
                let id = scope.types[name.as_str()];
                if skip_type_declaration(scope, name, &mut members[id.0], errors) {
                    continue;
                }
                members[id.0] = Some(ResolvedType::Definition(TypeBody {
                    name,
                    type_parameters: parameters.as_deref().unwrap_or_default(),
                    constructor,
                    bindings,
                    scope,
                }));
            }
            syntax::ModuleItem::Binding {
                name,
                body,
                parameters,
            } => {
                let parameters = parameters.as_deref().unwrap_or_default();
                let Some(ValueTarget::Binding(id)) = scope.values.get(name.as_str()).copied()
                else {
                    continue;
                };
                if id.0 < bindings.len() {
                    continue;
                }
                debug_assert_eq!(id.0, bindings.len());
                let body = if let Some(error) = scope.value_errors.get(name.as_str()) {
                    ResolvedBindingBody::Failed(record_resolve_failure(errors, error.clone()))
                } else {
                    match body {
                        syntax::BindingBody::Declaration(ty) => {
                            match resolve_type(ty, parameters, scope, declarations) {
                                Ok(ty) => ResolvedBindingBody::Declaration(ty),
                                Err(error) => ResolvedBindingBody::Failed(record_resolve_failure(
                                    errors, error,
                                )),
                            }
                        }
                        syntax::BindingBody::Definition(expr) => {
                            ResolvedBindingBody::Definition(expr)
                        }
                    }
                };
                bindings.push(ResolvedBinding {
                    name,
                    parameters,
                    body,
                });
            }
            _ => {}
        }
    }
}

fn skip_type_declaration(
    scope: &ModuleScope<'_>,
    name: &syntax::Identifier,
    member: &mut Option<ResolvedType<'_, '_>>,
    errors: &mut Vec<ResolveError>,
) -> bool {
    if member.is_some() {
        return true;
    }
    if let Some(error) = scope.type_errors.get(name.as_str()) {
        *member = Some(ResolvedType::Failed(record_resolve_failure(
            errors,
            error.clone(),
        )));
        return true;
    }
    false
}

fn record_resolve_failure(errors: &mut Vec<ResolveError>, error: ResolveError) -> usize {
    if matches!(
        &error,
        ResolveError::DuplicateType { .. }
            | ResolveError::DuplicateValue { .. }
            | ResolveError::Unsupported { .. }
    ) && let Some(id) = errors.iter().position(|reported| reported == &error)
    {
        return id;
    }
    let id = errors.len();
    errors.push(error);
    id
}

pub(crate) struct TypeScope<'a, 's, 'p> {
    pub(crate) scope: &'s ModuleScope<'a>,
    pub(crate) declarations: &'s [TypeDeclaration],
    pub(crate) parameters: &'p [&'a syntax::TypeParameter],
}

impl TypeScope<'_, '_, '_> {
    pub(crate) fn resolve_annotation(&self, ty: &syntax::Type) -> Result<Type, ResolveError> {
        resolve_type_with(
            ty,
            &|name| {
                self.parameters
                    .iter()
                    .rposition(|parameter| parameter.name.as_str() == name)
            },
            self.scope,
            self.declarations,
        )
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
        reference: &syntax::NameReference,
        count: usize,
        cursor: Option<Cursor>,
    ) -> Result<Option<Vec<Option<Type>>>, ResolveError> {
        let Some(explicit) = &reference.type_arguments else {
            return Ok(None);
        };
        if explicit.len() != count {
            return Err(ResolveError::TypeArgumentCount {
                name: reference.name.as_str().into(),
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
}

pub(crate) fn constructor_annotations(
    body: TypeBody<'_, '_>,
    declarations: &[TypeDeclaration],
) -> Result<Vec<Option<Type>>, ResolveError> {
    body.constructor
        .iter()
        .map(|parameter| {
            parameter
                .item
                .ty
                .as_ref()
                .map(|ty| resolve_type(ty, body.type_parameters, body.scope, declarations))
                .transpose()
        })
        .collect()
}

fn collect_members(
    owner_parameters: &[syntax::TypeParameter],
    members: &[syntax::Attributed<syntax::TypeMember>],
    scope: &ModuleScope<'_>,
    declarations: &[TypeDeclaration],
) -> Result<Vec<MemberDeclaration>, ResolveError> {
    let mut names = HashSet::new();
    members
        .iter()
        .map(|member| {
            let name = &member.item.name;
            if !names.insert(name.as_str()) {
                return Err(ResolveError::DuplicateMember {
                    name: name.as_str().into(),
                    cursor: name.cursor,
                });
            }
            let parameters = member.item.parameters.as_deref().unwrap_or_default();
            let lookup = |name: &str| {
                parameters
                    .iter()
                    .position(|parameter| parameter.name.as_str() == name)
                    .map(|index| owner_parameters.len() + index)
                    .or_else(|| {
                        owner_parameters
                            .iter()
                            .position(|parameter| parameter.name.as_str() == name)
                    })
            };
            Ok(MemberDeclaration {
                name: name.as_str().into(),
                type_parameters: parameters.to_vec(),
                ty: resolve_type_with(&member.item.ty, &lookup, scope, declarations)?,
            })
        })
        .collect()
}
