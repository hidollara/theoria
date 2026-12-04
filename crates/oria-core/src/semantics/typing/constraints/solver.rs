use super::super::{
    Type, TypeTarget, collect_alternatives, contains_match_type, inference::intersect,
    is_assignable, same_type,
};
use super::{
    BindingSolution, Constraints, Requirement, SolveStep, Term, TermId, union_remainder, union_type,
};
use std::{collections::BTreeMap, rc::Rc};

enum RequirementState {
    Satisfied,
    Pending,
    Conflict,
}

#[derive(Default)]
struct Bounds {
    lower: Vec<Type>,
    upper: Vec<Type>,
}

impl Constraints<'_> {
    fn solve_equalities(
        &mut self,
        mut equalities: Vec<(TermId, TermId)>,
        mut on_link: impl FnMut(TermId),
    ) -> Option<Vec<(TermId, TermId)>> {
        let mut unresolved = Vec::new();
        while let Some((left, right)) = equalities.pop() {
            let left = self.representative(left);
            let right = self.representative(right);
            if left == right {
                continue;
            }
            match (&self.terms[left], &self.terms[right]) {
                (Term::Pending(_), _) | (_, Term::Pending(_)) => {
                    unresolved.push((left, right));
                }
                (Term::Variable, _) if left >= self.frozen_terms && !self.contains(right, left) => {
                    self.terms[left] = Term::Link(right);
                    on_link(left);
                }
                (_, Term::Variable)
                    if right >= self.frozen_terms && !self.contains(left, right) =>
                {
                    self.terms[right] = Term::Link(left);
                    on_link(right);
                }
                (Term::Array(left), Term::Array(right)) => equalities.push((*left, *right)),
                (Term::Named(a, left), Term::Named(b, right))
                    if a == b && left.len() == right.len() =>
                {
                    equalities.extend(left.iter().copied().zip(right.iter().copied()));
                }
                (Term::Function(left, a), Term::Function(right, b))
                    if left.len() == right.len() =>
                {
                    equalities.extend(left.iter().copied().zip(right.iter().copied()));
                    equalities.push((*a, *b));
                }
                (Term::Union(_) | Term::Match { .. }, _)
                | (_, Term::Union(_) | Term::Match { .. }) => {
                    match (self.concrete_type(left), self.concrete_type(right)) {
                        (Some(left), Some(right)) if same_type(&left, &right) => {}
                        (Some(_), Some(_)) => return None,
                        _ => unresolved.push((left, right)),
                    }
                }
                _ => return None,
            }
        }
        Some(unresolved)
    }

    pub(super) fn solve_pending(&mut self, root: TermId) -> SolveStep {
        let resolved_match = self.resolve_matches();
        let equalities = std::mem::take(&mut self.equalities);
        let mut linked = false;
        let Some(unresolved) = self.solve_equalities(equalities, |_| linked = true) else {
            return SolveStep::Conflict;
        };
        if self.requirements.is_empty()
            && unresolved.is_empty()
            && self.pending_operations.is_empty()
        {
            return match self.solution(root) {
                Some(solution) => SolveStep::Solved(solution),
                None => SolveStep::Pending {
                    changed: linked || resolved_match,
                },
            };
        }

        let mut pending = std::mem::take(&mut self.requirements);
        let count = pending.len();
        let mut conflict = false;
        pending.retain(|requirement| match self.satisfy(requirement) {
            RequirementState::Satisfied => false,
            RequirementState::Pending => true,
            RequirementState::Conflict => {
                conflict = true;
                false
            }
        });
        if conflict {
            return SolveStep::Conflict;
        }

        let changed = resolved_match
            || linked
            || pending.len() != count
            || self.add_bound_equalities(&pending)
            || self.add_residual_equalities(&pending, &unresolved);
        self.requirements.extend(pending);
        self.equalities.extend(unresolved);
        SolveStep::Pending { changed }
    }

    fn resolve_matches(&mut self) -> bool {
        let mut pending = std::mem::take(&mut self.pending_matches);
        let count = pending.len();
        pending.retain(|&id| {
            let Term::Match {
                ty,
                arguments: Some(arguments),
            } = &self.terms[id]
            else {
                unreachable!("only matches awaiting type arguments are pending");
            };
            let substitutions = arguments
                .iter()
                .enumerate()
                .map(|(index, argument)| match argument {
                    Some(id) => self.concrete_type(*id),
                    None => Some(Type::Named {
                        target: TypeTarget::Parameter(index),
                        arguments: vec![],
                    }),
                })
                .collect::<Option<Vec<_>>>();
            let Some(substitutions) = substitutions else {
                return true;
            };
            let ty = ty.substitute(&substitutions);
            let resolved = self
                .type_term(&ty, None)
                .expect("a resolved match type is representable");
            self.terms[id] = Term::Link(resolved);
            false
        });
        self.pending_matches = pending;
        self.pending_matches.len() != count
    }

    fn satisfy(&mut self, requirement: &Requirement) -> RequirementState {
        let actual = self.representative(requirement.actual);
        let required = self.representative(requirement.expected);
        if actual == required {
            return RequirementState::Satisfied;
        }
        if let (Some(actual_type), Some(required_type)) =
            (self.concrete_type(actual), self.concrete_type(required))
        {
            if !is_assignable(&actual_type, &required_type) {
                return RequirementState::Conflict;
            }
            if matches!(required_type, Type::Union(_))
                && !matches!(actual_type, Type::Union(_))
                && !contains_match_type(&actual_type)
                && let Some(expression) = requirement.expression
            {
                self.expected.insert(expression, actual_type);
            }
            return RequirementState::Satisfied;
        }
        if let Term::Union(arms) = &self.terms[actual]
            && !matches!(self.terms[required], Term::Variable)
            && !self.awaiting_type(required)
        {
            self.requirements
                .extend(arms.iter().map(|&actual| Requirement {
                    actual,
                    expected: required,
                    expression: None,
                }));
            return RequirementState::Satisfied;
        }
        if let Term::Union(alternatives) = &self.terms[required] {
            if self.concrete_type(required).is_none()
                || matches!(self.terms[actual], Term::Match { .. } | Term::Pending(_))
            {
                return RequirementState::Pending;
            }
            let mut matching = alternatives
                .clone()
                .into_iter()
                .filter(|&alternative| self.compatible(actual, alternative));
            if let Some(alternative) = matching.next()
                && matching.next().is_none()
                && let Some(ty) = self.concrete_type(alternative)
            {
                if let Some(expression) = requirement.expression {
                    self.expected.insert(expression, ty);
                }
                self.equalities.push((actual, alternative));
                return RequirementState::Satisfied;
            }
            return RequirementState::Pending;
        }
        if matches!(
            self.terms[actual],
            Term::Variable | Term::Match { .. } | Term::Pending(_)
        ) || matches!(
            self.terms[required],
            Term::Variable | Term::Match { .. } | Term::Pending(_)
        ) {
            return RequirementState::Pending;
        }
        self.equalities.push((actual, required));
        RequirementState::Satisfied
    }

    fn solution(&mut self, root: TermId) -> Option<BindingSolution> {
        let ty = self.concrete_type(root)?;
        let applications = self
            .applications
            .iter()
            .map(|(&name, arguments)| {
                let arguments = arguments
                    .iter()
                    .map(|&id| self.concrete_type(id))
                    .collect::<Option<_>>()?;
                Some((name, arguments))
            })
            .collect::<Option<_>>()?;
        let lambda_parameters = self
            .lambda_parameters
            .iter()
            .map(|(&lambda, parameters)| {
                Some((
                    lambda,
                    parameters
                        .iter()
                        .map(|&id| self.concrete_type(id))
                        .collect::<Option<_>>()?,
                ))
            })
            .collect::<Option<_>>()?;
        Some(BindingSolution {
            ty,
            applications,
            expected: std::mem::take(&mut self.expected),
            lambda_parameters,
            locals: (!self.local_solutions.is_empty())
                .then(|| Rc::new(std::mem::take(&mut self.local_solutions))),
        })
    }

    fn add_bound_equalities(&mut self, requirements: &[Requirement]) -> bool {
        let mut bounds = BTreeMap::<TermId, Bounds>::new();
        let mut links = Vec::new();
        for requirement in requirements {
            let actual = self.representative(requirement.actual);
            let expected = self.representative(requirement.expected);
            match (&self.terms[actual], &self.terms[expected]) {
                (Term::Variable, Term::Variable) if actual != expected => {
                    links.push((actual, expected))
                }
                (Term::Variable, _) => {
                    if let Some(ty) = self.concrete_type(expected) {
                        bounds.entry(actual).or_default().upper.push(ty);
                    }
                }
                (_, Term::Variable) => {
                    if let Some(ty) = self.concrete_type(actual) {
                        bounds.entry(expected).or_default().lower.push(ty);
                    }
                }
                _ => {}
            }
        }
        loop {
            let mut changed = false;
            for &(source, target) in &links {
                let lower = bounds.get(&source).map(|bounds| bounds.lower.clone());
                let upper = bounds.get(&target).map(|bounds| bounds.upper.clone());
                if let Some(lower) = lower {
                    changed |= add_bounds(&mut bounds.entry(target).or_default().lower, lower);
                }
                if let Some(upper) = upper {
                    changed |= add_bounds(&mut bounds.entry(source).or_default().upper, upper);
                }
            }
            if !changed {
                break;
            }
        }
        let mut provisional = BTreeMap::<TermId, Vec<Type>>::new();
        for (source, target) in &links {
            let generic = self
                .applications
                .values()
                .flatten()
                .any(|&argument| self.representative(argument) == *target);
            if generic
                && bounds
                    .get(target)
                    .is_none_or(|bounds| bounds.lower.is_empty())
                && let Some(source) = bounds.get(source)
            {
                add_bounds(
                    provisional.entry(*target).or_default(),
                    source.upper.clone(),
                );
            }
        }
        for (&target, types) in &provisional {
            let mut allowed = types.clone();
            if let Some(target) = bounds.get(&target) {
                add_bounds(&mut allowed, target.upper.clone());
            }
            if let Some(candidate) = intersect(&allowed) {
                add_bounds(
                    &mut bounds.entry(target).or_default().upper,
                    vec![candidate.clone()],
                );
                for &(source, destination) in &links {
                    if destination == target {
                        add_bounds(
                            &mut bounds.entry(source).or_default().upper,
                            vec![candidate.clone()],
                        );
                    }
                }
            }
        }
        let mut from_inputs = Vec::new();
        let mut from_expectations = Vec::new();
        for (variable, bounds) in bounds {
            let array_items = self
                .array_items
                .iter()
                .filter(|&(&id, _)| self.representative(id) == variable)
                .flat_map(|(_, items)| items.iter().copied())
                .collect::<Vec<_>>();
            let parameter = self
                .lambda_parameters
                .values()
                .flatten()
                .chain(&self.scope_parameters)
                .any(|&id| self.representative(id) == variable);
            let fits = |ty: &Type| {
                bounds.lower.iter().all(|lower| is_assignable(lower, ty))
                    && bounds.upper.iter().all(|upper| is_assignable(ty, upper))
            };
            let from_lower = if !array_items.is_empty() {
                let mut alternatives = Vec::new();
                if let Some(items) = self.branch_inputs(&array_items) {
                    for ty in items {
                        collect_alternatives(&mut alternatives, ty);
                    }
                    Some(union_type(alternatives))
                } else {
                    None
                }
            } else {
                bounds.lower.iter().find(|ty| fits(ty)).cloned()
            };
            if let Some(candidate) = from_lower.filter(|ty| fits(ty)) {
                from_inputs.push((variable, candidate));
            } else if let Some(candidate) = intersect(&bounds.upper).filter(|ty| {
                (parameter || !matches!(ty, Type::Union(_)) || !bounds.lower.is_empty()) && fits(ty)
            }) {
                from_expectations.push((variable, candidate));
            }
        }
        let candidates = if from_inputs.is_empty() {
            from_expectations
        } else {
            from_inputs
        };
        let mut changed = false;
        for (variable, candidate) in candidates {
            if let Some(term) = self.type_term(&candidate, None) {
                self.equalities.push((variable, term));
                changed = true;
            }
        }
        changed
    }

    fn add_residual_equalities(
        &mut self,
        requirements: &[Requirement],
        equalities: &[(TermId, TermId)],
    ) -> bool {
        let mut residuals = BTreeMap::<TermId, Vec<Type>>::new();
        let coverage = requirements.iter().map(|r| (r.expected, r.actual));
        let equivalence = equalities.iter().flat_map(|&(a, b)| [(a, b), (b, a)]);
        for (pattern, input) in coverage.chain(equivalence) {
            let pattern = self.representative(pattern);
            if !matches!(self.terms[pattern], Term::Union(_)) {
                continue;
            }
            let Some(input) = self.concrete_type(input) else {
                continue;
            };
            let mut fixed = Vec::new();
            let mut open = Vec::new();
            if !self.union_arms(pattern, &mut fixed, &mut open) || open.is_empty() {
                continue;
            }
            let Some(remainder) = union_remainder(&input, fixed) else {
                continue;
            };
            for variable in open {
                let alternatives = residuals.entry(variable).or_default();
                for ty in &remainder {
                    collect_alternatives(alternatives, ty.clone());
                }
            }
        }
        let changed = !residuals.is_empty();
        for (variable, remainder) in residuals {
            let ty = self
                .type_term(&union_type(remainder), None)
                .expect("a residual of representable types is representable");
            self.equalities.push((variable, ty));
        }
        changed
    }

    fn union_arms(&self, id: TermId, fixed: &mut Vec<Type>, open: &mut Vec<TermId>) -> bool {
        let id = self.representative(id);
        match &self.terms[id] {
            Term::Union(arms) => arms.iter().all(|&arm| self.union_arms(arm, fixed, open)),
            Term::Variable => {
                open.push(id);
                true
            }
            _ => {
                if let Some(ty) = self.concrete_type(id) {
                    fixed.push(ty);
                    true
                } else {
                    false
                }
            }
        }
    }

    fn compatible(&mut self, left: TermId, right: TermId) -> bool {
        let mut linked = Vec::new();
        let compatible = self
            .solve_equalities(vec![(left, right)], |id| linked.push(id))
            .is_some_and(|unresolved| {
                unresolved.into_iter().all(|(left, right)| {
                    self.fixed_union_arms_fit(left, right) && self.fixed_union_arms_fit(right, left)
                }) && self.array_items.iter().all(|(&element, items)| {
                    self.concrete_type(element).is_none_or(|expected| {
                        items.iter().all(|&item| {
                            self.concrete_type(item)
                                .is_none_or(|actual| is_assignable(&actual, &expected))
                        })
                    })
                })
            });
        for id in linked {
            self.terms[id] = Term::Variable;
        }
        compatible
    }

    fn fixed_union_arms_fit(&self, pattern: TermId, known: TermId) -> bool {
        let pattern = self.representative(pattern);
        let Term::Union(arms) = &self.terms[pattern] else {
            return true;
        };
        let Some(known) = self.concrete_type(known) else {
            return true;
        };
        arms.iter().all(|&arm| {
            self.concrete_type(arm)
                .is_none_or(|fixed| is_assignable(&fixed, &known))
        })
    }
}

fn add_bounds(existing: &mut Vec<Type>, new: Vec<Type>) -> bool {
    let mut changed = false;
    for ty in new {
        if !existing.iter().any(|old| same_type(old, &ty)) {
            existing.push(ty);
            changed = true;
        }
    }
    changed
}
