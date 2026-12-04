use super::super::{
    ModuleScope, ResolveError, Type, TypeDeclaration, ValueId, resolve_type, resolve_type_with,
    values::{ValueTarget, resolve_definition, resolve_type_body},
};
use super::members::{DeclaredMembers, MemberState, TypeBody, collect_members};
use super::{Binding, CheckError, Checker, LibraryDiagnostic, State};
use crate::syntax;
use std::{collections::HashMap, ops::Range, ptr};

pub(super) struct Declarations<'a> {
    pub(super) types: Vec<TypeDeclaration>,
    scopes: Vec<ModuleScope<'a>>,
    next_id: usize,
}

pub(super) struct ResolvedDefinitions<'a, 's> {
    pub(super) bindings: Vec<Binding<'a, 's>>,
    pub(super) members: Vec<Option<MemberState<'a, 's>>>,
    pub(super) module_bindings: Vec<Range<usize>>,
    pub(super) targets: ValueTargets<'a>,
    pub(super) dependencies: Vec<Vec<ValueId>>,
    pub(super) constructor_ids_start: usize,
    pub(super) errors: Vec<LibraryDiagnostic>,
}

pub(super) struct ValueTargets<'a>(HashMap<*const syntax::Identifier, ValueTarget<'a>>);

impl<'a> ValueTargets<'a> {
    pub(super) fn get(&self, name: &syntax::Identifier) -> Option<ValueTarget<'a>> {
        self.0.get(&ptr::from_ref(name)).copied()
    }
}

pub(super) fn register_declarations<'a>(
    modules: &'a [syntax::Module],
) -> (Declarations<'a>, Vec<LibraryDiagnostic>) {
    let mut declarations = Vec::new();
    let mut next_id = 0;
    let mut errors = Vec::new();
    let scopes: Vec<_> = modules
        .iter()
        .enumerate()
        .map(|(index, module)| {
            let mut scope_errors = Vec::new();
            let mut scope = ModuleScope::collect_all(module, &mut declarations, &mut scope_errors);
            scope.module = index;
            scope.register_values(module, &mut next_id, &mut scope_errors);
            errors.extend(scope_errors.into_iter().map(|error| LibraryDiagnostic {
                module: index,
                error: CheckError::Resolve(error),
            }));
            scope
        })
        .collect();
    (
        Declarations {
            types: declarations,
            scopes,
            next_id,
        },
        errors,
    )
}

pub(super) fn resolve_definitions<'a, 's>(
    modules: &'a [syntax::Module],
    declarations: &'s Declarations<'a>,
    mut errors: Vec<LibraryDiagnostic>,
) -> ResolvedDefinitions<'a, 's> {
    let mut next_id = declarations.next_id;
    let mut bindings = Vec::new();
    let mut members: Vec<_> = (0..declarations.types.len()).map(|_| None).collect();
    let module_bindings = modules
        .iter()
        .zip(&declarations.scopes)
        .map(|(module, scope)| {
            let start = bindings.len();
            collect_bindings(
                module,
                scope,
                &declarations.types,
                &mut bindings,
                &mut members,
                &mut errors,
            );
            start..bindings.len()
        })
        .collect();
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
            *member = MemberState::Failed(record_resolve_failure(
                &mut errors,
                body.scope.module,
                error,
            ));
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
            binding.state = State::Failed(record_resolve_failure(
                &mut errors,
                binding.scope.module,
                error,
            ));
        }
    }
    ResolvedDefinitions {
        bindings,
        members,
        module_bindings,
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
    errors: &mut Vec<LibraryDiagnostic>,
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
                    Err(error) => {
                        MemberState::Failed(record_resolve_failure(errors, scope.module, error))
                    }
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
                    State::Failed(record_resolve_failure(errors, scope.module, error.clone()))
                } else {
                    match body {
                        syntax::BindingBody::Declaration(ty) => {
                            match resolve_type(ty, parameters, scope, declarations) {
                                Ok(ty) => State::Declared(ty),
                                Err(error) => State::Failed(record_resolve_failure(
                                    errors,
                                    scope.module,
                                    error,
                                )),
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
    errors: &mut Vec<LibraryDiagnostic>,
) -> bool {
    if member.is_some() {
        return true;
    }
    if let Some(error) = scope.type_errors.get(name.as_str()) {
        *member = Some(MemberState::Failed(record_resolve_failure(
            errors,
            scope.module,
            error.clone(),
        )));
        return true;
    }
    false
}

fn record_resolve_failure(
    errors: &mut Vec<LibraryDiagnostic>,
    module: usize,
    error: ResolveError,
) -> usize {
    let error = CheckError::Resolve(error);
    if matches!(
        &error,
        CheckError::Resolve(
            ResolveError::DuplicateType { .. }
                | ResolveError::DuplicateValue { .. }
                | ResolveError::Unsupported { .. }
        )
    ) && let Some(id) = errors
        .iter()
        .position(|reported| reported.module == module && reported.error == error)
    {
        return id;
    }
    let id = errors.len();
    errors.push(LibraryDiagnostic { module, error });
    id
}

impl Checker<'_, '_> {
    pub(super) fn resolve_annotation(&self, ty: &syntax::Type) -> Result<Type, CheckError> {
        resolve_type_with(
            ty,
            &|name| {
                self.type_parameters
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
}
