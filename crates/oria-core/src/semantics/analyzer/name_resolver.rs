mod annotations;
mod contracts;
mod scope;
mod values;

pub(super) use self::annotations::TypeScope;
pub use self::annotations::resolve_binding_types;
pub(super) use self::contracts::ResolvedImplementation;
pub(super) use self::contracts::resolve_bounds;
pub(super) use self::scope::ModuleScope;
pub use self::values::resolve_values;

use self::annotations::{resolve_type, resolve_type_with};
use self::values::{resolve_definition, resolve_type_body};
use super::Definition;
use crate::semantics::{
    ContractDeclaration, ContractId, MemberDeclaration, ResolveError, Type, TypeDeclaration,
    TypeId, ValueId,
};
use crate::syntax;
use std::{
    collections::{HashMap, HashSet},
    ptr,
};

pub(crate) fn resolve_module(root: &syntax::Module) -> ResolvedModule<'_> {
    let mut declarations = Vec::new();
    let mut next_id = 0;
    let mut contract_count = 0;
    let mut errors = Vec::new();
    let scope = ModuleScope::collect_names(
        root,
        &mut declarations,
        &mut next_id,
        &mut contract_count,
        &mut errors,
    );

    let mut bindings = Vec::new();
    let mut members: Vec<_> = (0..declarations.len()).map(|_| None).collect();
    resolve_module_items(
        root,
        &scope,
        &declarations,
        &mut bindings,
        &mut members,
        &mut errors,
    );
    // Implementations are checked as ordinary functions with a required type.
    // Their bindings have IDs, but no name in the module's value namespace.
    let named_bindings = bindings.len();
    let (contracts, implementations) = contracts::resolve_contracts(
        root,
        &scope,
        &mut declarations,
        contract_count,
        &mut bindings,
        &mut errors,
    );
    let mut value_targets = ValueTargets::default();
    let (type_scopes, mut value_scopes) =
        scope.definition_scopes(declarations.len(), named_bindings);
    value_scopes.extend(
        implementations
            .iter()
            .map(|implementation| scope.descendant(&implementation.path)),
    );
    // Reserve module-level helper IDs before assigning IDs to their local parameters.
    let functions =
        bindings
            .iter()
            .zip(&value_scopes)
            .enumerate()
            .filter_map(|(index, (binding, &scope))| {
                let ResolvedBindingBody::Declaration(Type::Function { parameters, .. }) =
                    &binding.body
                else {
                    return None;
                };
                Some((
                    Definition::Binding(ValueId(index)),
                    binding.name,
                    binding.parameters,
                    parameters,
                    scope,
                ))
            });
    let constructors =
        members
            .iter()
            .zip(&type_scopes)
            .enumerate()
            .filter_map(|(index, (member, &scope))| {
                let Some(ResolvedType::Declaration {
                    name,
                    constructor: Some(parameters),
                    ..
                }) = member
                else {
                    return None;
                };
                let id = TypeId(index);
                Some((
                    Definition::Type(id),
                    *name,
                    scope.type_parameters[&id],
                    parameters,
                    scope,
                ))
            });
    let declared_defaults: Vec<_> = functions
        .chain(constructors)
        .filter_map(|(owner, name, generics, types, scope)| {
            let tag = scope.tags.get(name.as_str())?.as_ref().ok()?;
            tag.parameters
                .iter()
                .any(|slot| slot.default.is_some())
                .then(|| (owner, name, generics, types.clone(), tag, scope))
        })
        .collect();
    next_id = bindings.len()
        + declared_defaults
            .iter()
            .map(|(_, _, _, _, tag, _)| {
                tag.parameters
                    .iter()
                    .filter(|slot| slot.default.is_some())
                    .count()
            })
            .sum::<usize>();
    let mut helper_dependencies = Vec::new();
    let mut default_owners = Vec::new();
    let first_helper = bindings.len();
    for (owner, name, generics, types, tag, scope) in declared_defaults {
        for (body, references) in values::resolve_declared_defaults(
            tag,
            &types,
            scope,
            &mut next_id,
            &mut value_targets,
            bindings.len(),
            &mut errors,
        ) {
            default_owners.push(owner);
            bindings.push(ResolvedBinding {
                name,
                parameters: generics,
                body,
            });
            value_scopes.push(scope);
            helper_dependencies.push(references);
        }
    }
    let binding_count = bindings.len();
    for (member, &scope) in members.iter_mut().zip(&type_scopes) {
        let Some(member) = member else {
            continue;
        };
        let ResolvedType::Definition(body) = member else {
            continue;
        };
        if let Err(error) = resolve_type_body(
            body.constructor,
            body.bindings,
            scope,
            &mut next_id,
            &mut value_targets,
        ) {
            *member = ResolvedType::Failed(record_resolve_failure(&mut errors, error));
        }
    }
    let mut dependencies = vec![Vec::new(); binding_count];
    for (index, references) in helper_dependencies.into_iter().enumerate() {
        dependencies[first_helper + index] = references
            .into_iter()
            .filter(|id| id.0 < binding_count)
            .collect();
    }
    for ((binding, dependencies), &scope) in bindings
        .iter_mut()
        .zip(&mut dependencies)
        .zip(&value_scopes)
    {
        let (expr, tagged_lambda) = match binding.body {
            ResolvedBindingBody::Definition(expr) => {
                let tagged_lambda = scope.tagged_lambda(binding.name.as_str());
                (expr, tagged_lambda)
            }
            ResolvedBindingBody::Implementation {
                body: Some(expr), ..
            } => (expr, None),
            _ => continue,
        };
        match resolve_definition(expr, tagged_lambda, scope, &mut next_id, &mut value_targets) {
            Ok(references) => {
                for reference in references {
                    let id = reference.target;
                    if id.0 < binding_count && !dependencies.contains(&id) {
                        dependencies.push(id);
                    }
                }
            }
            Err(error) => {
                binding.body =
                    ResolvedBindingBody::Failed(record_resolve_failure(&mut errors, error))
            }
        }
    }
    ResolvedModule {
        declarations,
        scope,
        bindings,
        named_bindings,
        default_owners,
        contracts,
        implementations,
        members,
        targets: value_targets,
        dependencies,
        constructor_ids_start: next_id,
        errors,
    }
}

pub(crate) struct ResolvedBinding<'a> {
    pub(crate) name: &'a syntax::Identifier,
    pub(crate) parameters: &'a [syntax::TypeParameter],
    pub(crate) body: ResolvedBindingBody<'a>,
}

pub(crate) enum ResolvedBindingBody<'a> {
    Default {
        expr: &'a syntax::Expr,
        inputs: Vec<(ValueId, Type)>,
        result: Type,
    },
    Declaration(Type),
    Definition(&'a syntax::Expr),
    Implementation {
        index: usize,
        body: Option<&'a syntax::Expr>,
    },
    Failed(usize),
}

pub(crate) enum ResolvedType<'a> {
    Declaration {
        name: &'a syntax::Identifier,
        constructor: Option<Vec<Type>>,
        members: Vec<MemberDeclaration>,
    },
    Definition(TypeBody<'a>),
    Failed(usize),
}

#[derive(Clone, Copy)]
pub(crate) struct TypeBody<'a> {
    pub(crate) name: &'a syntax::Identifier,
    pub(crate) type_parameters: &'a [syntax::TypeParameter],
    pub(crate) constructor: &'a [syntax::Attributed<syntax::Parameter>],
    pub(crate) bindings: &'a [syntax::Attributed<syntax::BindingDefinition>],
}

pub(crate) struct ResolvedModule<'a> {
    pub(super) default_owners: Vec<Definition>,
    pub(crate) declarations: Vec<TypeDeclaration>,
    pub(crate) scope: ModuleScope<'a>,
    pub(crate) bindings: Vec<ResolvedBinding<'a>>,
    pub(crate) named_bindings: usize,
    pub(crate) contracts: Vec<Option<ContractDeclaration>>,
    pub(crate) implementations: Vec<ResolvedImplementation<'a>>,
    pub(crate) members: Vec<Option<ResolvedType<'a>>>,
    pub(crate) targets: ValueTargets<'a>,
    pub(crate) dependencies: Vec<Vec<ValueId>>,
    pub(crate) constructor_ids_start: usize,
    pub(crate) errors: Vec<ResolveError>,
}

#[derive(Default)]
pub(crate) struct ValueTargets<'a> {
    fixed: HashMap<*const syntax::Identifier, std::sync::Arc<[Type]>>,
    pub(super) declared_default_functions: HashMap<ValueId, ValueId>,
    names: HashMap<*const syntax::Identifier, ValueTarget<'a>>,
    tags: HashMap<*const syntax::Tag, ResolvedTag<'a>>,
    defaults: HashMap<ValueId, ResolvedDefault<'a>>,
}

pub(super) struct ResolvedDefault<'a> {
    pub(super) expr: &'a syntax::Expr,
    pub(super) captures: Vec<ValueId>,
    /// The referenced parameter positions, in declaration order.
    pub(super) dependencies: Vec<usize>,
}

pub(super) struct ResolvedTag<'a> {
    pub(super) target: ValueTarget<'a>,
    pub(super) name: &'a syntax::Identifier,
    pub(super) parameters: Vec<Option<&'a syntax::Identifier>>,
    pub(super) arguments: Vec<(usize, CallArgument<'a>)>,
}

#[derive(Clone, Copy)]
pub(super) enum CallArgument<'a> {
    Expr(&'a syntax::Expr),
    Array(&'a [syntax::Expr]),
}

impl<'a> ValueTargets<'a> {
    pub(super) fn application_arguments(
        &self,
        scope: &TypeScope<'_, '_, '_>,
        name: &syntax::Identifier,
        explicit: Option<&[syntax::TypeArgument]>,
        count: usize,
        cursor: Option<crate::Cursor>,
    ) -> Result<Option<Vec<Option<Type>>>, ResolveError> {
        if let Some(fixed) = self.fixed.get(&ptr::from_ref(name)) {
            return fixed_application(name, explicit, fixed, count)
                .map(|args| Some(args.into_iter().map(Some).collect()));
        }
        scope.explicit_type_arguments(name, explicit, count, cursor)
    }

    pub(crate) fn get(&self, name: &syntax::Identifier) -> Option<ValueTarget<'a>> {
        self.names.get(&ptr::from_ref(name)).copied()
    }

    pub(super) fn tag(&self, tag: &syntax::Tag) -> Option<&ResolvedTag<'a>> {
        self.tags.get(&ptr::from_ref(tag))
    }

    pub(super) fn parameter_default(&self, parameter: ValueId) -> Option<&ResolvedDefault<'a>> {
        self.defaults.get(&parameter)
    }

    pub(super) fn parameters_with_defaults(&self) -> impl Iterator<Item = ValueId> + '_ {
        self.defaults.keys().copied()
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

fn resolve_module_items<'a>(
    module: &'a syntax::Module,
    scope: &ModuleScope<'a>,
    declarations: &[TypeDeclaration],
    bindings: &mut Vec<ResolvedBinding<'a>>,
    members: &mut [Option<ResolvedType<'a>>],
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
                        name,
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
                        members: resolve_member_declarations(
                            parameters,
                            declared,
                            scope,
                            declarations,
                        )?,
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
    let mut seen = HashSet::new();
    for item in &module.items {
        if let syntax::ModuleItem::Module { name, body } = &item.item
            && let Some(child) = scope.modules.get(name.as_str())
            && seen.insert(name.as_str())
        {
            resolve_module_items(body, child, declarations, bindings, members, errors);
        }
    }
}

fn skip_type_declaration(
    scope: &ModuleScope<'_>,
    name: &syntax::Identifier,
    member: &mut Option<ResolvedType<'_>>,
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
            | ResolveError::InvalidTag {
                cursor: Some(_),
                ..
            }
            | ResolveError::Unsupported { .. }
    ) && let Some(id) = errors.iter().position(|reported| reported == &error)
    {
        return id;
    }
    let id = errors.len();
    errors.push(error);
    id
}

fn resolve_member_declarations(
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

#[derive(Clone, Copy)]
pub(super) enum ValueTarget<'a> {
    Binding(ValueId),
    Constructor(TypeId, &'a [syntax::TypeParameter]),
    Contract(ContractId),
}

fn fixed_application(
    name: &syntax::Identifier,
    explicit: Option<&[syntax::TypeArgument]>,
    fixed: &[Type],
    count: usize,
) -> Result<Vec<Type>, ResolveError> {
    if let Some(explicit) = explicit {
        return Err(ResolveError::TypeArgumentCount {
            name: name.as_str().into(),
            expected: 0,
            actual: explicit.len(),
            cursor: name.cursor,
        });
    }
    if fixed.len() != count {
        return Err(ResolveError::TypeArgumentCount {
            name: name.as_str().into(),
            expected: count,
            actual: fixed.len(),
            cursor: name.cursor,
        });
    }
    Ok(fixed.to_vec())
}
