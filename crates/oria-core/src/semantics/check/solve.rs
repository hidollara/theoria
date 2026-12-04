use super::super::{Type, TypeId, ValueId};
use super::constraints::{ApplicationTypes, BindingSolution, ConstraintWork, SolveStep};
use super::members::{MemberState, TypeBody, TypeCandidates};
use super::{CheckError, Checker, Definition, MemberDeclaration, State};
use crate::Cursor;
use std::{collections::HashSet, rc::Rc};

enum DefinitionWork<'a> {
    Unprepared,
    Solving(Box<ConstraintWork<'a>>),
    Solved(BindingSolution),
    Stopped(ApplicationTypes),
    Diagnostic,
}

pub(super) enum DefinitionResult {
    Solved(BindingSolution),
    Unresolved(ApplicationTypes),
}

impl DefinitionWork<'_> {
    fn take_result(&mut self) -> DefinitionResult {
        match std::mem::replace(self, Self::Diagnostic) {
            Self::Solved(solution) => DefinitionResult::Solved(solution),
            Self::Solving(constraints) => {
                DefinitionResult::Unresolved(constraints.resolved_applications())
            }
            Self::Stopped(applications) => DefinitionResult::Unresolved(applications),
            _ => DefinitionResult::Unresolved(ApplicationTypes::new()),
        }
    }
}

pub(super) fn unresolved_cycle<'a, T: Copy + 'a>(
    roots: impl IntoIterator<Item = ValueId>,
    dependencies: impl Fn(ValueId) -> Option<&'a [(ValueId, T)]>,
) -> Option<(ValueId, T)> {
    let mut active = HashSet::new();
    let mut visited = HashSet::new();
    let mut stack = Vec::new();
    for root in roots {
        stack.push((root, None, false));
        while let Some((id, reference, returning)) = stack.pop() {
            if returning {
                active.remove(&id);
                continue;
            }
            let Some(targets) = dependencies(id) else {
                continue;
            };
            if active.contains(&id) {
                return reference.map(|reference| (id, reference));
            }
            if visited.insert(id) {
                active.insert(id);
                stack.push((id, None, true));
                stack.extend(
                    targets
                        .iter()
                        .rev()
                        .map(|&(id, reference)| (id, Some(reference), false)),
                );
            }
        }
    }
    None
}

fn dependency_order(dependencies: &[Vec<ValueId>]) -> Vec<ValueId> {
    let mut dependents = vec![vec![]; dependencies.len()];
    for (index, targets) in dependencies.iter().enumerate() {
        for target in targets {
            dependents[target.0].push(ValueId(index));
        }
    }

    let mut visited = vec![false; dependencies.len()];
    let mut finished = Vec::new();
    let mut stack = Vec::new();
    for index in 0..dependencies.len() {
        stack.push((ValueId(index), false));
        while let Some((id, returning)) = stack.pop() {
            if returning {
                finished.push(id);
            } else if !std::mem::replace(&mut visited[id.0], true) {
                stack.push((id, true));
                stack.extend(
                    dependencies[id.0]
                        .iter()
                        .rev()
                        .map(|&target| (target, false)),
                );
            }
        }
    }

    // Visit the reverse edges to keep mutually dependent definitions together.
    // The resulting groups are reversed for validation of dependencies first.
    visited.fill(false);
    let mut order = Vec::new();
    let mut stack = Vec::new();
    for id in finished.into_iter().rev() {
        let start = order.len();
        stack.push(id);
        while let Some(id) = stack.pop() {
            if !std::mem::replace(&mut visited[id.0], true) {
                order.push(id);
                stack.extend(&dependents[id.0]);
            }
        }
        order[start..].sort_unstable_by_key(|id| std::cmp::Reverse(id.0));
    }
    order.reverse();
    order
}

impl<'a, 's> Checker<'a, 's> {
    pub(super) fn check_definitions(&mut self, dependencies: &[Vec<ValueId>]) {
        let mut pending: Vec<_> = dependency_order(dependencies)
            .into_iter()
            .filter(|id| matches!(self.bindings[id.0].state, State::Pending(_)))
            .collect();
        let mut work: Vec<_> = (0..self.bindings.len())
            .map(|_| DefinitionWork::Unprepared)
            .collect();
        let mut type_work: Vec<_> = (0..self.members.len())
            .map(|_| DefinitionWork::Unprepared)
            .collect();
        let mut checked_types = false;
        while !pending.is_empty() || !checked_types {
            let mut changed = false;
            if !checked_types {
                for (index, work) in type_work.iter_mut().enumerate() {
                    if let Some(MemberState::Pending(body)) = &self.members[index] {
                        changed |= self.advance_type_definition(TypeId(index), *body, work);
                    }
                }
            }
            for &id in &pending {
                if matches!(self.bindings[id.0].state, State::Pending(_)) {
                    changed |= self.advance_module_binding(id, &mut work[id.0]);
                }
            }
            pending.retain(|id| matches!(self.bindings[id.0].state, State::Pending(_)));
            if changed {
                continue;
            }
            if !checked_types {
                // A type body can use a binding's signature. Collect and propagate
                // these signatures before validating the constructor and its members.
                for (candidate, work) in self.type_candidates.iter_mut().zip(&mut type_work) {
                    candidate.result = Some(work.take_result());
                }
                for index in 0..self.members.len() {
                    if let Some(MemberState::Pending(body)) = &self.members[index] {
                        self.propagated_failure = None;
                        let _ = self.check_type_definition(TypeId(index), body.name.cursor);
                    }
                }
                checked_types = true;
                continue;
            }

            let mut finished = 0;
            for &id in &pending {
                finished += 1;
                if !matches!(self.bindings[id.0].state, State::Pending(_)) {
                    continue;
                }
                if matches!(work[id.0], DefinitionWork::Solving(_))
                    && let Some((target, cursor)) = self.stalled_cycle(id, &work)
                {
                    self.propagated_failure = None;
                    let error = CheckError::CannotInferCycle {
                        name: self.bindings[target.0].name.as_str().into(),
                        cursor,
                    };
                    self.fail_module_binding(target, &error);
                    // Leave this definition for the next round if it depends on the
                    // failed cycle. Its diagnostic comes from the failed binding.
                    finished -= 1;
                    break;
                }
                let needs_diagnostic = !matches!(work[id.0], DefinitionWork::Solved(_));
                if let DefinitionWork::Solving(constraints) = &work[id.0]
                    && let Some(error) = constraints.stalled_local_cycle()
                {
                    self.propagated_failure = None;
                    self.fail_module_binding(id, &error);
                } else {
                    self.check_module_binding(id, work[id.0].take_result());
                }
                if needs_diagnostic {
                    // Validating a stalled definition can provide new information to a
                    // dependent, so let the pending work see it before diagnosing it.
                    break;
                }
            }
            pending.drain(..finished);
        }
    }

    fn advance_type_definition(
        &mut self,
        owner: TypeId,
        body: TypeBody<'a, 's>,
        work: &mut DefinitionWork<'a>,
    ) -> bool {
        if matches!(
            work,
            DefinitionWork::Solved(_) | DefinitionWork::Stopped(_) | DefinitionWork::Diagnostic
        ) {
            return false;
        }
        self.propagated_failure = None;
        let previous_scope = std::mem::replace(&mut self.scope, body.scope);
        let previous_parameters = std::mem::replace(
            &mut self.type_parameters,
            body.type_parameters.iter().collect(),
        );
        let previous_definition = self.checking_definition.replace(Definition::Type(owner));
        let mut changed = false;
        if matches!(work, DefinitionWork::Unprepared) {
            *work = match self.prepare_type_constraints(owner, body) {
                Ok(Some(constraints)) => {
                    changed = true;
                    DefinitionWork::Solving(Box::new(constraints))
                }
                _ => DefinitionWork::Diagnostic,
            };
        }
        if let DefinitionWork::Solving(constraints) = work {
            let step = constraints.step(self);
            changed |= matches!(
                step,
                Ok(SolveStep::Pending { changed: true } | SolveStep::Solved(_))
            );
            if changed {
                let constructor = self.constructor_id(owner);
                self.type_signatures.insert(
                    constructor,
                    (owner, Rc::new(constraints.signature(constructor))),
                );
                let parameters = constraints.constructor_parameters();
                let mut members = Vec::with_capacity(body.bindings.len());
                for binding in body.bindings {
                    let local = &binding.item;
                    let id = self.local_id(&local.name);
                    let signature = constraints.local_signature(id);
                    if let Some(signature) = signature {
                        self.type_signatures
                            .insert(id, (owner, Rc::clone(signature)));
                    }
                    members.push(signature.and_then(|signature| {
                        Some(MemberDeclaration {
                            name: local.name.as_str().into(),
                            type_parameters: local.parameters.clone().unwrap_or_default(),
                            ty: signature.known.clone()?,
                        })
                    }));
                }
                self.type_candidates[owner.0] = TypeCandidates {
                    constructor: parameters,
                    members,
                    result: None,
                };
            }
            match step {
                Ok(SolveStep::Pending { .. }) => {}
                Ok(SolveStep::Solved(solution)) => *work = DefinitionWork::Solved(solution),
                Ok(SolveStep::Unsupported) => {
                    *work = DefinitionWork::Stopped(constraints.resolved_applications());
                }
                _ => *work = DefinitionWork::Diagnostic,
            }
        }
        self.scope = previous_scope;
        self.type_parameters = previous_parameters;
        self.checking_definition = previous_definition;
        changed
    }

    pub(super) fn constructor_id(&self, owner: TypeId) -> ValueId {
        ValueId(self.constructor_ids_start + owner.0)
    }

    fn stalled_cycle(
        &self,
        root: ValueId,
        work: &[DefinitionWork<'_>],
    ) -> Option<(ValueId, Option<Cursor>)> {
        unresolved_cycle([root], |id| {
            (matches!(self.bindings[id.0].state, State::Pending(_))
                && matches!(work[id.0], DefinitionWork::Solving(_))
                && self.inferred_binding_type(id).is_none())
            .then_some(self.incomplete_dependencies[id.0].as_slice())
        })
    }

    pub(super) fn record_incomplete_dependency(&mut self, id: ValueId, cursor: Option<Cursor>) {
        if let Some(Definition::Binding(definition)) = self.checking_definition {
            let dependencies = &mut self.incomplete_dependencies[definition.0];
            if !dependencies.iter().any(|&(target, _)| target == id) {
                dependencies.push((id, cursor));
            }
        }
    }

    pub(super) fn inferred_binding_type(&self, id: ValueId) -> Option<&Type> {
        self.signatures.get(id.0)?.as_ref()?.known.as_ref()
    }

    fn advance_module_binding(&mut self, id: ValueId, work: &mut DefinitionWork<'a>) -> bool {
        let binding = &self.bindings[id.0];
        let State::Pending(expr) = binding.state else {
            unreachable!("only pending module bindings can be advanced");
        };
        if let Err(error) = binding.check_bounds(binding.name.cursor) {
            self.propagated_failure = None;
            self.fail_module_binding(id, &error);
            return true;
        }
        if matches!(
            work,
            DefinitionWork::Solved(_) | DefinitionWork::Stopped(_) | DefinitionWork::Diagnostic
        ) {
            return false;
        }

        let result = self.in_module_scope(id, |checker| {
            if matches!(work, DefinitionWork::Unprepared) {
                *work = match checker.prepare_definition_constraints(expr)? {
                    Some(constraints) => DefinitionWork::Solving(Box::new(constraints)),
                    None => DefinitionWork::Diagnostic,
                };
            }
            let DefinitionWork::Solving(constraints) = work else {
                return Ok(false);
            };
            let step = constraints.step(checker)?;
            let mut changed = false;
            match step {
                SolveStep::Pending { changed: progress } => {
                    if progress || checker.signatures[id.0].is_none() {
                        let signature = Some(constraints.signature(id));
                        if signature != checker.signatures[id.0] {
                            checker.signatures[id.0] = signature;
                            changed = true;
                        }
                    }
                    changed |= progress;
                }
                SolveStep::Solved(solution) => {
                    checker.signatures[id.0] = Some(constraints.signature(id));
                    *work = DefinitionWork::Solved(solution);
                    changed = true;
                }
                SolveStep::Conflict => *work = DefinitionWork::Diagnostic,
                SolveStep::Unsupported => {
                    *work = DefinitionWork::Stopped(constraints.resolved_applications())
                }
            }
            Ok(changed)
        });
        match result {
            Ok(changed) => changed,
            Err(error) => {
                self.fail_module_binding(id, &error);
                true
            }
        }
    }
}
