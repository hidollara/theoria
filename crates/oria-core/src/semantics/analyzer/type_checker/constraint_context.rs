use super::super::name_resolver::{ModuleScope, TypeScope, ValueTargets, constructor_id};
use super::constraints::Signature;
use super::members::{MemberState, TypeCandidates, constructed_type};
use super::{BindingEntry, CheckError, Definition, TypeChecker};
use crate::semantics::MemberDeclaration;
use crate::semantics::{Type, TypeDeclaration, TypeId, ValueId};
use crate::{Cursor, syntax};
use std::{collections::HashMap, rc::Rc};

pub(super) struct ConstraintContext<'a, 's, 'c> {
    pub(super) implementations: &'c [&'s crate::semantics::ContractImplementation],
    pub(super) contracts: &'s [Option<crate::semantics::ContractDeclaration>],
    pub(super) declarations: &'s [TypeDeclaration],
    pub(super) members: &'c [Option<MemberState<'a>>],
    pub(super) type_candidates: &'c [TypeCandidates],
    pub(super) type_signatures: &'c HashMap<ValueId, (TypeId, Rc<Signature>)>,
    constructor_ids_start: usize,
    scope: &'s ModuleScope<'a>,
    type_scopes: &'c [&'s ModuleScope<'a>],
    pub(super) type_parameters: Vec<&'a syntax::TypeParameter>,
    pub(super) bindings: &'c [BindingEntry<'a>],
    pub(super) signatures: &'c [Option<Signature>],
    pub(super) value_targets: &'c ValueTargets<'a>,
    errors: &'c [CheckError],
    pub(super) propagated_failure: Option<usize>,
    type_dependencies: Vec<TypeId>,
    incomplete_dependencies: Vec<(ValueId, Option<Cursor>)>,
}

impl<'a, 's> ConstraintContext<'a, 's, '_> {
    pub(super) fn type_scope(&self) -> TypeScope<'a, 's, '_> {
        TypeScope {
            scope: self.scope,
            declarations: self.declarations,
            parameters: &self.type_parameters,
        }
    }

    pub(super) fn record_type_dependency(&mut self, owner: TypeId) {
        self.type_dependencies.push(owner);
    }

    pub(super) fn constructor_id(&self, owner: TypeId) -> ValueId {
        constructor_id(self.constructor_ids_start, owner)
    }

    pub(super) fn record_incomplete_dependency(&mut self, id: ValueId, cursor: Option<Cursor>) {
        self.incomplete_dependencies.push((id, cursor));
    }

    pub(super) fn propagate_failure(&mut self, failure: usize) -> CheckError {
        self.propagated_failure = Some(failure);
        self.errors[failure].clone()
    }

    pub(super) fn known_constructor(&self, owner: TypeId, type_parameters: usize) -> Option<Type> {
        let parameters = match self.members[owner.0].as_ref()? {
            MemberState::Checked(declared) => declared.constructor_parameters(),
            MemberState::Pending(body) | MemberState::Inferring(body) => {
                match &self.type_candidates[owner.0].constructor {
                    Some(types) => types.clone(),
                    None => TypeScope {
                        scope: self.type_scopes[owner.0],
                        ..self.type_scope()
                    }
                    .constructor_annotations(*body)
                    .ok()?
                    .into_iter()
                    .collect::<Option<_>>()?,
                }
            }
            MemberState::Failed(_) => return None,
        };
        Some(Type::Function {
            parameters,
            result: Box::new(constructed_type(owner, type_parameters)),
        })
    }

    pub(super) fn known_member(&self, owner: TypeId, name: &str) -> Option<&MemberDeclaration> {
        let member = match self.members[owner.0].as_ref()? {
            MemberState::Checked(declared) => declared.member(name),
            MemberState::Pending(_) | MemberState::Inferring(_) => {
                self.type_candidates[owner.0].member(name)
            }
            MemberState::Failed(_) => None,
        };
        member.map(|(_, member)| member)
    }
}

impl<'a, 's> TypeChecker<'a, 's> {
    pub(super) fn with_constraint_context<T>(
        &mut self,
        run: impl FnOnce(&mut ConstraintContext<'a, 's, '_>) -> T,
    ) -> T {
        let mut context = ConstraintContext {
            implementations: &self.implementations,
            contracts: self.contracts,
            declarations: self.declarations,
            members: &self.members,
            type_candidates: &self.type_candidates,
            type_signatures: &self.type_signatures,
            constructor_ids_start: self.constructor_ids_start,
            scope: self.definition_scope(),
            type_scopes: &self.type_scopes,
            type_parameters: self.type_parameters.clone(),
            bindings: &self.bindings,
            signatures: &self.signatures,
            value_targets: &self.value_targets,
            errors: &self.errors,
            propagated_failure: self.propagated_failure,
            type_dependencies: Vec::new(),
            incomplete_dependencies: Vec::new(),
        };
        let result = run(&mut context);
        let ConstraintContext {
            propagated_failure,
            type_dependencies,
            incomplete_dependencies,
            ..
        } = context;
        self.propagated_failure = propagated_failure;
        for owner in type_dependencies {
            self.record_checked_dependency(Definition::Type(owner));
        }
        if let Some(Definition::Binding(definition)) = self.checking_definition {
            let dependencies = &mut self.incomplete_dependencies[definition.0];
            for (id, cursor) in incomplete_dependencies {
                if !dependencies.iter().any(|&(target, _)| target == id) {
                    dependencies.push((id, cursor));
                }
            }
        }
        result
    }
}
