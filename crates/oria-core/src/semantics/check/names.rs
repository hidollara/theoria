use super::super::resolve::{ModuleScope, resolve_type, resolve_type_with};
use super::super::{
    ResolveError, Type, TypeDeclaration, ValueId,
    values::{ValueTarget, resolve_definition, resolve_type_body},
};
use super::members::{DeclaredMembers, MemberState, TypeBody, collect_members};
use super::{Binding, CheckError, Checker, State};
use crate::{Cursor, syntax};
use std::{collections::HashMap, ptr};

pub(super) struct Declarations<'a> {
    pub(super) types: Vec<TypeDeclaration>,
    scope: ModuleScope<'a>,
    next_id: usize,
}

pub(super) struct ResolvedDefinitions<'a, 's> {
    pub(super) bindings: Vec<Binding<'a, 's>>,
    pub(super) members: Vec<Option<MemberState<'a, 's>>>,
    pub(super) targets: ValueTargets<'a>,
    pub(super) dependencies: Vec<Vec<ValueId>>,
    pub(super) constructor_ids_start: usize,
    pub(super) errors: Vec<CheckError>,
}

pub(super) struct ValueTargets<'a>(HashMap<*const syntax::Identifier, ValueTarget<'a>>);

impl<'a> ValueTargets<'a> {
    pub(super) fn get(&self, name: &syntax::Identifier) -> Option<ValueTarget<'a>> {
        self.0.get(&ptr::from_ref(name)).copied()
    }

    pub(super) fn local_id(&self, name: &syntax::Identifier) -> ValueId {
        let Some(ValueTarget::Binding(id)) = self.get(name) else {
            unreachable!("a local declaration has a binding target");
        };
        id
    }
}

pub(super) fn constructor_id(start: usize, owner: super::TypeId) -> ValueId {
    ValueId(start + owner.0)
}

pub(super) fn register_declarations<'a>(
    root: &'a syntax::Module,
) -> (Declarations<'a>, Vec<CheckError>) {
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
        errors.into_iter().map(CheckError::Resolve).collect(),
    )
}

pub(super) fn resolve_definitions<'a, 's>(
    root: &'a syntax::Module,
    declarations: &'s Declarations<'a>,
    mut errors: Vec<CheckError>,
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
        let MemberState::Pending(body) = member else {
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
            *member = MemberState::Failed(record_resolve_failure(&mut errors, error));
        }
    }
    let binding_count = bindings.len();
    let mut dependencies = vec![Vec::new(); binding_count];
    for (binding, dependencies) in bindings.iter_mut().zip(&mut dependencies) {
        let State::Pending(expr) = binding.state else {
            continue;
        };
        if let Err(error) = resolve_definition(expr, binding.scope, &mut next_id, |name, target| {
            value_targets.insert(ptr::from_ref(name), target);
            if let ValueTarget::Binding(id) = target
                && id.0 < binding_count
                && !dependencies.contains(&id)
            {
                dependencies.push(id);
            }
        }) {
            binding.state = State::Failed(record_resolve_failure(&mut errors, error));
        }
    }
    ResolvedDefinitions {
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
    bindings: &mut Vec<Binding<'a, 's>>,
    members: &mut [Option<MemberState<'a, 's>>],
    errors: &mut Vec<CheckError>,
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
                    Ok(DeclaredMembers {
                        native_constructor: constructor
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
                        definition: None,
                    })
                })();
                members[id.0] = Some(match declared {
                    Ok(declared) => MemberState::Checked(declared),
                    Err(error) => MemberState::Failed(record_resolve_failure(errors, error)),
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
                members[id.0] = Some(MemberState::Pending(TypeBody {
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
                let state = if let Some(error) = scope.value_errors.get(name.as_str()) {
                    State::Failed(record_resolve_failure(errors, error.clone()))
                } else {
                    match body {
                        syntax::BindingBody::Declaration(ty) => {
                            match resolve_type(ty, parameters, scope, declarations) {
                                Ok(ty) => State::Declared(ty),
                                Err(error) => State::Failed(record_resolve_failure(errors, error)),
                            }
                        }
                        syntax::BindingBody::Definition(expr) => State::Pending(expr),
                    }
                };
                bindings.push(Binding {
                    name,
                    parameters,
                    enclosing_type_parameters: Vec::new(),
                    scope,

                    state,
                });
            }
            _ => {}
        }
    }
}

fn skip_type_declaration(
    scope: &ModuleScope<'_>,
    name: &syntax::Identifier,
    member: &mut Option<MemberState<'_, '_>>,
    errors: &mut Vec<CheckError>,
) -> bool {
    if member.is_some() {
        return true;
    }
    if let Some(error) = scope.type_errors.get(name.as_str()) {
        *member = Some(MemberState::Failed(record_resolve_failure(
            errors,
            error.clone(),
        )));
        return true;
    }
    false
}

fn record_resolve_failure(errors: &mut Vec<CheckError>, error: ResolveError) -> usize {
    let error = CheckError::Resolve(error);
    if matches!(
        &error,
        CheckError::Resolve(
            ResolveError::DuplicateType { .. }
                | ResolveError::DuplicateValue { .. }
                | ResolveError::Unsupported { .. }
        )
    ) && let Some(id) = errors.iter().position(|reported| reported == &error)
    {
        return id;
    }
    let id = errors.len();
    errors.push(error);
    id
}

pub(super) struct TypeScope<'a, 's, 'p> {
    pub(super) scope: &'s ModuleScope<'a>,
    pub(super) declarations: &'s [TypeDeclaration],
    pub(super) parameters: &'p [&'a syntax::TypeParameter],
}

impl TypeScope<'_, '_, '_> {
    pub(super) fn resolve_annotation(&self, ty: &syntax::Type) -> Result<Type, CheckError> {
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
        .map_err(CheckError::Resolve)
    }

    pub(super) fn lambda_annotations(
        &self,
        lambda: &syntax::Lambda,
    ) -> Result<Vec<Option<Type>>, CheckError> {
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
    pub(super) fn explicit_type_arguments(
        &self,
        reference: &syntax::NameReference,
        count: usize,
        cursor: Option<Cursor>,
    ) -> Result<Option<Vec<Option<Type>>>, CheckError> {
        let Some(explicit) = &reference.type_arguments else {
            return Ok(None);
        };
        if explicit.len() != count {
            return Err(CheckError::Resolve(ResolveError::TypeArgumentCount {
                name: reference.name.as_str().into(),
                expected: count,
                actual: explicit.len(),
                cursor,
            }));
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

impl<'a, 's> Checker<'a, 's> {
    pub(super) fn type_scope(&self) -> TypeScope<'a, 's, '_> {
        TypeScope {
            scope: self.scope,
            declarations: self.declarations,
            parameters: &self.type_parameters,
        }
    }
}

pub(super) fn constructor_annotations(
    body: TypeBody<'_, '_>,
    declarations: &[TypeDeclaration],
) -> Result<Vec<Option<Type>>, CheckError> {
    body.constructor
        .iter()
        .map(|parameter| {
            parameter
                .item
                .ty
                .as_ref()
                .map(|ty| {
                    resolve_type(ty, body.type_parameters, body.scope, declarations)
                        .map_err(CheckError::Resolve)
                })
                .transpose()
        })
        .collect()
}
