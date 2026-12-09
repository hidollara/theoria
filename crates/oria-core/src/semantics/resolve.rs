mod annotations;
mod scope;

pub(super) use self::annotations::TypeScope;
pub use self::annotations::{BindingType, BindingTypes, resolve_binding_types};
pub(super) use self::scope::ModuleScope;

use self::annotations::{resolve_type, resolve_type_with};
use crate::semantics::checked::MemberDeclaration;
use crate::semantics::types::{Type, TypeDeclaration, TypeId};
use crate::semantics::values::{ValueId, ValueTarget, resolve_definition, resolve_type_body};
use crate::{Cursor, syntax};
use std::{
    collections::{HashMap, HashSet},
    error::Error,
    fmt, ptr,
};

pub(crate) fn resolve_module(root: &syntax::Module) -> ResolvedModule<'_> {
    let mut declarations = Vec::new();
    let mut next_id = 0;
    let mut errors = Vec::new();
    let scope = ModuleScope::collect_names(root, &mut declarations, &mut next_id, &mut errors);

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
    let mut value_targets = HashMap::new();
    for member in members.iter_mut().flatten() {
        let ResolvedType::Definition(body) = member else {
            continue;
        };
        if let Err(error) = resolve_type_body(
            body.constructor,
            body.bindings,
            &scope,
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
        if let Err(error) = resolve_definition(expr, &scope, &mut next_id, |name, target| {
            value_targets.insert(ptr::from_ref(name), target);
            if let ValueTarget::Binding(id) = target
                && id.0 < binding_count
                && !dependencies.contains(&id)
            {
                dependencies.push(id);
            }
        }) {
            binding.body = ResolvedBindingBody::Failed(record_resolve_failure(&mut errors, error));
        }
    }
    ResolvedModule {
        declarations,
        scope,
        bindings,
        members,
        targets: ValueTargets(value_targets),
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
    Declaration(Type),
    Definition(&'a syntax::Expr),
    Failed(usize),
}

pub(crate) enum ResolvedType<'a> {
    Declaration {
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
    pub(crate) declarations: Vec<TypeDeclaration>,
    pub(crate) scope: ModuleScope<'a>,
    pub(crate) bindings: Vec<ResolvedBinding<'a>>,
    pub(crate) members: Vec<Option<ResolvedType<'a>>>,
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
