use super::{
    CheckError, Checker, State, Type, TypeTarget, ValueId, ValueTarget, collect_alternatives,
    is_assignable, same_type,
};
use crate::syntax::{Expr, Identifier, NameReference};
use std::{collections::HashMap, ptr};

type TermId = usize;

enum Term {
    Variable,
    Link(TermId),
    Named(TypeTarget, Vec<TermId>),
    Array(TermId),
    Function(Vec<TermId>, TermId),
    Union(Vec<TermId>),
}

struct Requirement {
    actual: TermId,
    expected: TermId,
    expression: *const Expr,
}

#[derive(Default)]
struct Constraints {
    terms: Vec<Term>,
    equalities: Vec<(TermId, TermId)>,
    requirements: Vec<Requirement>,
    parameters: HashMap<ValueId, TermId>,
    applications: HashMap<*const Identifier, Vec<TermId>>,
    dependency_error: Option<CheckError>,
}

pub(super) struct BindingSolution {
    pub(super) ty: Type,
    pub(super) applications: HashMap<*const Identifier, Vec<Type>>,
    pub(super) expected: HashMap<*const Expr, Type>,
}

impl Checker<'_, '_> {
    pub(super) fn solve_expression_constraints(
        &mut self,
        expr: &Expr,
        expected: Option<&Type>,
    ) -> Result<Option<BindingSolution>, CheckError> {
        if !self.parameter_requirements.is_empty() {
            return Ok(None);
        }
        let mut constraints = Constraints::default();
        let root = constraints.expression(self, expr, false);
        if let Some(error) = constraints.dependency_error {
            return Err(error);
        }
        let Some(root) = root else { return Ok(None) };
        if let Some(expected) = expected {
            let Some(expected) = constraints.type_term(expected, None) else {
                return Ok(None);
            };
            constraints.requirements.push(Requirement {
                actual: root,
                expected,
                expression: ptr::from_ref(expr),
            });
        }
        Ok(constraints.solve(root))
    }
}

impl Constraints {
    fn expression(
        &mut self,
        checker: &mut Checker<'_, '_>,
        expr: &Expr,
        called: bool,
    ) -> Option<TermId> {
        match expr {
            Expr::Name(reference) => self.reference(checker, reference, called),
            Expr::Body(body) if body.bindings.as_ref().is_none_or(Vec::is_empty) => {
                self.expression(checker, &body.result, called)
            }
            Expr::Lambda(lambda) => {
                let mut parameters = Vec::new();
                for parameter in &lambda.parameters {
                    let parameter = &parameter.item;
                    let ty = if let Some(ty) = &parameter.ty {
                        self.type_term(&checker.resolve_annotation(ty).ok()?, None)?
                    } else {
                        self.term(Term::Variable)
                    };
                    self.parameters
                        .insert(checker.local_id(&parameter.name), ty);
                    parameters.push(ty);
                }
                let result = self.expression(checker, &lambda.body, false)?;
                Some(self.term(Term::Function(parameters, result)))
            }
            Expr::Call { callee, arguments } => {
                let callee = self.expression(checker, callee, true)?;
                let actual = arguments
                    .iter()
                    .map(|argument| self.expression(checker, argument, false))
                    .collect::<Option<Vec<_>>>()?;
                if let Term::Function(parameters, result) = &self.terms[callee] {
                    if parameters.len() != actual.len() {
                        return None;
                    }
                    self.requirements
                        .extend(arguments.iter().zip(actual).zip(parameters).map(
                            |((expr, actual), &expected)| Requirement {
                                actual,
                                expected,
                                expression: ptr::from_ref(expr),
                            },
                        ));
                    return Some(*result);
                }
                let result = self.term(Term::Variable);
                let callable = self.term(Term::Function(actual, result));
                self.equalities.push((callee, callable));
                Some(result)
            }
            Expr::Ascribed { expr, ty } => {
                let expected = self.type_term(&checker.resolve_annotation(ty).ok()?, None)?;
                let actual = if let Term::Union(arms) = &self.terms[expected]
                    && arms
                        .iter()
                        .any(|&arm| matches!(self.terms[arm], Term::Array(_)))
                {
                    self.array_expression(checker, expr)?
                } else {
                    self.expression(checker, expr, false)?
                };
                self.requirements.push(Requirement {
                    actual,
                    expected,
                    expression: ptr::from_ref(expr.as_ref()),
                });
                Some(expected)
            }
            _ => None,
        }
    }

    fn array_expression(
        &mut self,
        checker: &mut Checker<'_, '_>,
        mut expr: &Expr,
    ) -> Option<TermId> {
        while let Expr::Body(body) = expr
            && body.bindings.as_ref().is_none_or(Vec::is_empty)
        {
            expr = &body.result;
        }
        let Expr::Array(items) = expr else {
            return self.expression(checker, expr, false);
        };
        let element = self.term(Term::Variable);
        for item in items {
            let actual = self.array_expression(checker, item)?;
            self.requirements.push(Requirement {
                actual,
                expected: element,
                expression: ptr::from_ref(item),
            });
        }
        Some(self.term(Term::Array(element)))
    }

    fn reference(
        &mut self,
        checker: &mut Checker<'_, '_>,
        reference: &NameReference,
        called: bool,
    ) -> Option<TermId> {
        let key = ptr::from_ref(&reference.name);
        let ValueTarget::Binding(id) = checker.value_targets[&key] else {
            return None;
        };
        if reference.type_arguments.is_none() {
            if let Some(&ty) = self.parameters.get(&id) {
                return Some(ty);
            }
            if let Some(ty) = checker.local_types.get(&id) {
                return self.type_term(ty, None);
            }
        }
        let binding = checker.binding(id)?;
        if !binding.enclosing_type_parameters.is_empty()
            || binding
                .parameters
                .iter()
                .any(|parameter| !parameter.bounds.is_empty())
        {
            return None;
        }
        if matches!(binding.state, State::Pending(_))
            && let Err(error) = checker.infer_binding(id, reference.name.cursor)
        {
            self.dependency_error = Some(error);
            return None;
        }
        let binding = checker.binding(id)?;
        let signature = match &binding.state {
            State::Declared(ty) => ty,
            State::Checked(expr) => &expr.ty,
            _ => return None,
        };
        let count = binding.parameters.len();
        if count == 0 {
            return if reference.type_arguments.is_none() {
                self.type_term(signature, None)
            } else {
                None
            };
        }
        if reference.type_arguments.is_none() && !called {
            return None;
        }
        let explicit = checker
            .explicit_type_arguments(reference, count, reference.name.cursor)
            .ok()?
            .unwrap_or_else(|| vec![None; count]);
        let arguments = explicit
            .iter()
            .map(|ty| match ty {
                Some(ty) => self.type_term(ty, None),
                None => Some(self.term(Term::Variable)),
            })
            .collect::<Option<Vec<_>>>()?;
        let ty = self.type_term(signature, Some(&arguments))?;
        self.applications.insert(key, arguments);
        Some(ty)
    }

    fn type_term(&mut self, ty: &Type, arguments: Option<&[TermId]>) -> Option<TermId> {
        let term = match ty {
            Type::Named {
                target: TypeTarget::Parameter(index),
                ..
            } if let Some(arguments) = arguments => {
                return arguments.get(*index).copied();
            }
            Type::Named {
                target,
                arguments: parts,
            } => Term::Named(
                *target,
                parts
                    .iter()
                    .map(|ty| self.type_term(ty, arguments))
                    .collect::<Option<_>>()?,
            ),
            Type::Array(element) => Term::Array(self.type_term(element, arguments)?),
            Type::Function { parameters, result } => Term::Function(
                parameters
                    .iter()
                    .map(|ty| self.type_term(ty, arguments))
                    .collect::<Option<_>>()?,
                self.type_term(result, arguments)?,
            ),
            Type::Union(items) => {
                let mut alternatives = Vec::new();
                for item in items {
                    collect_alternatives(&mut alternatives, item.clone());
                }
                Term::Union(
                    alternatives
                        .iter()
                        .map(|ty| self.type_term(ty, arguments))
                        .collect::<Option<_>>()?,
                )
            }
            Type::Match(_) => return None,
        };
        Some(self.term(term))
    }

    fn term(&mut self, term: Term) -> TermId {
        let id = self.terms.len();
        self.terms.push(term);
        id
    }

    fn representative(&self, mut id: TermId) -> TermId {
        while let Term::Link(next) = self.terms[id] {
            id = next;
        }
        id
    }

    fn contains(&self, id: TermId, variable: TermId) -> bool {
        let id = self.representative(id);
        if id == variable {
            return true;
        }
        match &self.terms[id] {
            Term::Named(_, arguments) | Term::Union(arguments) => {
                arguments.iter().any(|&id| self.contains(id, variable))
            }
            Term::Array(element) => self.contains(*element, variable),
            Term::Function(parameters, result) => parameters
                .iter()
                .chain([result])
                .any(|&id| self.contains(id, variable)),
            Term::Variable => false,
            Term::Link(_) => unreachable!("a representative has no link"),
        }
    }

    fn solve_equalities(
        &mut self,
        mut equalities: Vec<(TermId, TermId)>,
        mut on_link: impl FnMut(TermId),
    ) -> Option<()> {
        while let Some((left, right)) = equalities.pop() {
            let left = self.representative(left);
            let right = self.representative(right);
            if left == right {
                continue;
            }
            match (&self.terms[left], &self.terms[right]) {
                (Term::Variable, _) if !self.contains(right, left) => {
                    self.terms[left] = Term::Link(right);
                    on_link(left);
                }
                (_, Term::Variable) if !self.contains(left, right) => {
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
                (Term::Union(_), _) | (_, Term::Union(_))
                    if same_type(&self.concrete_type(left)?, &self.concrete_type(right)?) => {}
                _ => return None,
            }
        }
        Some(())
    }

    fn solve(mut self, root: TermId) -> Option<BindingSolution> {
        let mut expected = HashMap::new();
        let mut pending = std::mem::take(&mut self.requirements);
        loop {
            let equalities = std::mem::take(&mut self.equalities);
            self.solve_equalities(equalities, |_| {})?;
            if pending.is_empty() {
                break;
            }
            let count = pending.len();
            pending.retain(|requirement| {
                let actual = self.representative(requirement.actual);
                let required = self.representative(requirement.expected);
                if let Term::Union(alternatives) = &self.terms[required] {
                    let Some(required_type) = self.concrete_type(required) else {
                        return true;
                    };
                    if let Some(actual_type) = self.concrete_type(actual) {
                        if !is_assignable(&actual_type, &required_type) {
                            return true;
                        }
                        if !matches!(actual_type, Type::Union(_)) {
                            expected.insert(requirement.expression, actual_type);
                        }
                        return false;
                    }
                    let mut matching = alternatives
                        .clone()
                        .into_iter()
                        .filter(|&alternative| self.compatible(actual, alternative));
                    if let Some(alternative) = matching.next()
                        && matching.next().is_none()
                        && let Some(ty) = self.concrete_type(alternative)
                    {
                        expected.insert(requirement.expression, ty);
                        self.equalities.push((actual, alternative));
                        return false;
                    }
                    return true;
                }
                self.equalities.push((actual, required));
                false
            });
            if pending.len() == count {
                return None;
            }
        }
        if self.applications.is_empty() && expected.is_empty() {
            return None;
        }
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
        Some(BindingSolution {
            ty,
            applications,
            expected,
        })
    }

    fn compatible(&mut self, left: TermId, right: TermId) -> bool {
        let mut linked = Vec::new();
        let compatible = self
            .solve_equalities(vec![(left, right)], |id| linked.push(id))
            .is_some();
        for id in linked {
            self.terms[id] = Term::Variable;
        }
        compatible
    }

    fn concrete_type(&self, id: TermId) -> Option<Type> {
        Some(match &self.terms[self.representative(id)] {
            Term::Named(target, arguments) => Type::Named {
                target: *target,
                arguments: arguments
                    .iter()
                    .map(|&id| self.concrete_type(id))
                    .collect::<Option<_>>()?,
            },
            Term::Array(element) => Type::Array(Box::new(self.concrete_type(*element)?)),
            Term::Function(parameters, result) => Type::Function {
                parameters: parameters
                    .iter()
                    .map(|&id| self.concrete_type(id))
                    .collect::<Option<_>>()?,
                result: Box::new(self.concrete_type(*result)?),
            },
            Term::Union(alternatives) => Type::Union(
                alternatives
                    .iter()
                    .map(|&id| self.concrete_type(id))
                    .collect::<Option<_>>()?,
            ),
            Term::Variable => return None,
            Term::Link(_) => unreachable!("a representative has no link"),
        })
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        parse_from_str,
        semantics::{CheckError, check_bindings},
    };

    #[test]
    fn nested_calls_share_constraints_from_the_enclosing_definition() {
        let module = parse_from_str(
            "type A: {}
             a: A
             id<T>: [T] T
             make<T>: [] T
             apply<I, O>: [[I] O, I] O
             consume: [A] A
             value = consume(apply(id<_>, make()))",
        )
        .unwrap();
        let checked = check_bindings(&module).unwrap();
        assert_eq!(checked.bindings[5].ty(), checked.bindings[0].ty());
    }

    #[test]
    fn a_requirement_at_a_use_site_cannot_solve_a_separate_binding() {
        let module = parse_from_str(
            "type A: {}
             make<T>: [] T
             consume: [A] A
             unresolved = make()
             value = consume(unresolved)",
        )
        .unwrap();
        assert!(matches!(
            check_bindings(&module),
            Err(CheckError::CannotInferTypeArgument { parameter, .. }) if parameter.as_ref() == "T"
        ));
    }

    #[test]
    fn a_union_ascription_can_select_the_only_compatible_callback_or_call_result() {
        let module = parse_from_str(
            "type A: {} type B: {} type Box<T>: {}
             make<T>: [] Box<T>
             callback: ([A] A) | ([A, A] A)
             sameType: ([A] B) | ([B] B)
             boxOrB: Box<A> | B
             one = ([x] x): ([A] A) | ([A, A] A)
             same = ([x] x): ([A] B) | ([B] B)
             boxed = make(): Box<A> | B",
        )
        .unwrap();
        let checked = check_bindings(&module).unwrap();
        assert_eq!(checked.bindings[4].ty(), checked.bindings[1].ty());
        assert_eq!(checked.bindings[5].ty(), checked.bindings[2].ty());
        assert_eq!(checked.bindings[6].ty(), checked.bindings[3].ty());
    }

    #[test]
    fn a_typed_array_item_can_eliminate_a_union_alternative_for_the_whole_array() {
        let module = parse_from_str(
            "type A: {} type B: {}
             a: A
             expected: **A | **B
             nested = *(*(), *(a)): **A | **B",
        )
        .unwrap();
        let checked = check_bindings(&module).unwrap();
        assert_eq!(checked.bindings[2].ty(), checked.bindings[1].ty());
    }

    #[test]
    fn an_expected_union_does_not_choose_between_equally_compatible_callbacks() {
        let module = parse_from_str(
            "type A: {} type B: {}
             value = ([x] x): ([A] A) | ([B] B)",
        )
        .unwrap();
        assert!(matches!(
            check_bindings(&module),
            Err(CheckError::CannotInferParameter { name, .. }) if name.as_ref() == "x"
        ));
    }

    #[test]
    fn a_forward_reference_is_solved_from_its_own_definition() {
        let module = parse_from_str(
            "type A: {}
             a: A
             make<T>: [] T
             apply<I, O>: [[I] O, I] O
             consume: [A] A
             value = consume(apply(id<_>, make()))
             id<T> = [x: T] x",
        )
        .unwrap();
        let checked = check_bindings(&module).unwrap();
        assert_eq!(checked.bindings[4].ty(), checked.bindings[0].ty());
    }

    #[test]
    fn a_scope_and_a_reachable_branch_can_solve_nested_calls() {
        let module = parse_from_str(
            "type A: {}
             a: A
             id<T>: [T] T
             make<T>: [] T
             apply<I, O>: [[I] O, I] O
             consume: [A] A
             scoped = (localConsume(apply(id<_>, make()))) { localConsume = consume }
             branched = ?(a)[[x] consume(apply(id<_>, make()))]",
        )
        .unwrap();
        let checked = check_bindings(&module).unwrap();
        assert_eq!(checked.bindings[5].ty(), checked.bindings[0].ty());
        assert_eq!(checked.bindings[6].ty(), checked.bindings[0].ty());
    }

    #[test]
    fn a_requirement_in_the_body_cannot_solve_a_local_binding() {
        let module = parse_from_str(
            "type A: {}
             make<T>: [] T
             consume: [A] A
             value = (consume(local)) { local = make() }",
        )
        .unwrap();
        assert!(matches!(
            check_bindings(&module),
            Err(CheckError::CannotInferTypeArgument { parameter, .. }) if parameter.as_ref() == "T"
        ));
    }
}
