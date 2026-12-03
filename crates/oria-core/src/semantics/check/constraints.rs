use super::{Checker, State, Type, TypeTarget, ValueId, ValueTarget};
use crate::syntax::{Expr, Identifier, NameReference};
use std::{collections::HashMap, ptr};

type TermId = usize;

enum Term {
    Variable,
    Link(TermId),
    Named(TypeTarget, Vec<TermId>),
    Array(TermId),
    Function(Vec<TermId>, TermId),
}

#[derive(Default)]
struct Constraints {
    terms: Vec<Term>,
    equalities: Vec<(TermId, TermId)>,
    parameters: HashMap<ValueId, TermId>,
    applications: HashMap<*const Identifier, Vec<TermId>>,
}

pub(super) struct BindingSolution {
    pub(super) ty: Type,
    pub(super) applications: HashMap<*const Identifier, Vec<Type>>,
}

impl Checker<'_, '_> {
    pub(super) fn solve_binding_constraints(&self, expr: &Expr) -> Option<BindingSolution> {
        if !self.parameter_requirements.is_empty() {
            return None;
        }
        let mut constraints = Constraints::default();
        let root = constraints.expression(self, expr, false)?;
        if constraints.applications.is_empty() {
            return None;
        }
        constraints.solve(root)
    }
}

impl Constraints {
    fn expression(
        &mut self,
        checker: &Checker<'_, '_>,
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
                let parameters = arguments
                    .iter()
                    .map(|argument| self.expression(checker, argument, false))
                    .collect::<Option<_>>()?;
                let result = self.term(Term::Variable);
                let callable = self.term(Term::Function(parameters, result));
                self.equalities.push((callee, callable));
                Some(result)
            }
            Expr::Ascribed { expr, ty } => {
                let expected = self.type_term(&checker.resolve_annotation(ty).ok()?, None)?;
                let actual = self.expression(checker, expr, false)?;
                self.equalities.push((actual, expected));
                Some(expected)
            }
            _ => None,
        }
    }

    fn reference(
        &mut self,
        checker: &Checker<'_, '_>,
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
            // These types require assignability and residual constraints.
            Type::Union(_) | Type::Match(_) => return None,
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
            Term::Named(_, arguments) => arguments.iter().any(|&id| self.contains(id, variable)),
            Term::Array(element) => self.contains(*element, variable),
            Term::Function(parameters, result) => parameters
                .iter()
                .chain([result])
                .any(|&id| self.contains(id, variable)),
            Term::Variable => false,
            Term::Link(_) => unreachable!("a representative has no link"),
        }
    }

    fn solve(mut self, root: TermId) -> Option<BindingSolution> {
        while let Some((left, right)) = self.equalities.pop() {
            let left = self.representative(left);
            let right = self.representative(right);
            if left == right {
                continue;
            }
            match (&self.terms[left], &self.terms[right]) {
                (Term::Variable, _) if !self.contains(right, left) => {
                    self.terms[left] = Term::Link(right);
                }
                (_, Term::Variable) if !self.contains(left, right) => {
                    self.terms[right] = Term::Link(left);
                }
                (Term::Array(left), Term::Array(right)) => self.equalities.push((*left, *right)),
                (Term::Named(a, left), Term::Named(b, right))
                    if a == b && left.len() == right.len() =>
                {
                    self.equalities
                        .extend(left.iter().copied().zip(right.iter().copied()));
                }
                (Term::Function(left, a), Term::Function(right, b))
                    if left.len() == right.len() =>
                {
                    self.equalities
                        .extend(left.iter().copied().zip(right.iter().copied()));
                    self.equalities.push((*a, *b));
                }
                _ => return None,
            }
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
        Some(BindingSolution { ty, applications })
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
}
