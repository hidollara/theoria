use super::{
    CheckError, Checker, ExprKind, Type, TypedExpr, ValueId, collect_alternatives, is_assignable,
    same_type,
};
use crate::{
    Cursor,
    semantics::{TypeTarget, values::ValueTarget},
    syntax,
};
use std::{collections::HashMap, ptr};

pub(super) struct LambdaResultConstraint<'p> {
    pub(super) source: &'p Type,
    pub(super) target: usize,
    pub(super) cursor: Option<Cursor>,
}

#[derive(Default)]
pub(super) struct ParameterRequirements {
    candidate: Option<Type>,
    required: Vec<Type>,
}

impl ParameterRequirements {
    pub(super) fn use_type(
        &mut self,
        expected: Option<&Type>,
        name: &syntax::Identifier,
        cursor: Option<Cursor>,
    ) -> Result<Type, CheckError> {
        if let Some(expected) = expected {
            if !self.required.iter().any(|ty| same_type(ty, expected)) {
                self.required.push(expected.clone());
            }
            return Ok(expected.clone());
        }
        self.candidate
            .clone()
            .ok_or_else(|| CheckError::CannotInferParameter {
                name: name.as_str().into(),
                cursor,
            })
    }
}

impl<'a> Checker<'a, '_> {
    pub(super) fn lambda_result_constraint<'p>(
        &self,
        mut expr: &syntax::Expr,
        mut expected: &'p Type,
        first_type_argument: usize,
    ) -> Option<LambdaResultConstraint<'p>> {
        let mut types = HashMap::new();
        loop {
            match expr {
                syntax::Expr::Body(body) => {
                    for binding in body.bindings.iter().flatten() {
                        let binding = &binding.item;
                        if binding.parameters.is_some() {
                            return None;
                        }
                        let ty = self.parameter_type_source(&binding.expr, &types)?;
                        types.insert(self.local_id(&binding.name), ty);
                    }
                    expr = &body.result;
                }
                syntax::Expr::Lambda(lambda) => {
                    let Type::Function { parameters, result } = expected else {
                        return None;
                    };
                    if parameters.len() != lambda.parameters.len() {
                        return None;
                    }
                    for (parameter, ty) in lambda.parameters.iter().zip(parameters) {
                        if parameter.item.ty.is_some() {
                            return None;
                        }
                        types.insert(self.local_id(&parameter.item.name), ty);
                    }
                    expr = &lambda.body;
                    expected = result;
                }
                syntax::Expr::Name(reference) => {
                    let Type::Named {
                        target: TypeTarget::Parameter(target),
                        ..
                    } = expected
                    else {
                        return None;
                    };
                    return Some(LambdaResultConstraint {
                        source: self.parameter_type_source(expr, &types)?,
                        target: target.checked_sub(first_type_argument)?,
                        cursor: reference.name.cursor,
                    });
                }
                _ => return None,
            }
        }
    }

    fn parameter_type_source<'p>(
        &self,
        mut expr: &syntax::Expr,
        types: &HashMap<ValueId, &'p Type>,
    ) -> Option<&'p Type> {
        while let syntax::Expr::Body(body) = expr
            && body.bindings.as_ref().is_none_or(Vec::is_empty)
        {
            expr = &body.result;
        }
        let syntax::Expr::Name(reference) = expr else {
            return None;
        };
        if reference.type_arguments.is_some() {
            return None;
        }
        let ValueTarget::Binding(id) = self.value_targets[&ptr::from_ref(&reference.name)] else {
            return None;
        };
        types.get(&id).copied()
    }

    pub(super) fn check_parameter_scope<T>(
        &mut self,
        declarations: &[syntax::Attributed<syntax::Parameter>],
        parameters: &[ValueId],
        parameter_types: &mut [Option<Type>],
        mut check: impl FnMut(&mut Self) -> Result<T, CheckError>,
    ) -> Result<T, CheckError> {
        for (&id, ty) in parameters.iter().zip(parameter_types.iter()) {
            if let Some(ty) = ty {
                self.local_types.insert(id, ty.clone());
            }
        }
        let result = self
            .solve_parameters(declarations, parameters, parameter_types, &mut check)
            .and_then(|()| check(self));
        for id in parameters {
            self.local_types.remove(id);
            self.parameter_requirements.remove(id);
        }
        result
    }

    fn solve_parameters<T>(
        &mut self,
        declarations: &[syntax::Attributed<syntax::Parameter>],
        parameters: &[ValueId],
        parameter_types: &mut [Option<Type>],
        check: &mut impl FnMut(&mut Self) -> Result<T, CheckError>,
    ) -> Result<(), CheckError> {
        let unknown: Vec<_> = parameters
            .iter()
            .copied()
            .zip(parameter_types.iter())
            .zip(declarations)
            .filter_map(|((id, ty), parameter)| ty.is_none().then_some((id, &parameter.item.name)))
            .collect();
        if !unknown.is_empty() {
            for &(id, _) in &unknown {
                self.parameter_requirements
                    .insert(id, ParameterRequirements::default());
            }
            loop {
                // Probe with the current parameter bounds. The checked body is built only after solving.
                if let Err(error) = check(self)
                    && !error.needs_expected_type()
                {
                    return Err(error);
                }
                let mut changed = false;
                for &(id, name) in &unknown {
                    let requirements = &self.parameter_requirements[&id];
                    if requirements.required.is_empty() {
                        continue;
                    }
                    let candidate = intersect(&requirements.required).ok_or_else(|| {
                        CheckError::ConflictingParameterRequirements {
                            name: name.as_str().into(),
                            requirements: requirements
                                .required
                                .iter()
                                .map(|ty| self.describe(ty))
                                .collect(),
                            cursor: name.cursor,
                        }
                    })?;
                    let requirements = self
                        .parameter_requirements
                        .get_mut(&id)
                        .expect("an unknown parameter has a slot");
                    if requirements
                        .candidate
                        .as_ref()
                        .is_none_or(|old| !same_type(old, &candidate))
                    {
                        requirements.candidate = Some(candidate);
                        changed = true;
                    }
                }
                // Each slot gains its first finite set of alternatives once. Later passes can only narrow it.
                if !changed {
                    break;
                }
            }

            for ((&id, ty), parameter) in parameters.iter().zip(parameter_types).zip(declarations) {
                if let Some(requirements) = self.parameter_requirements.remove(&id) {
                    let name = &parameter.item.name;
                    let candidate =
                        requirements
                            .candidate
                            .ok_or_else(|| CheckError::CannotInferParameter {
                                name: name.as_str().into(),
                                cursor: name.cursor,
                            })?;
                    self.local_types.insert(id, candidate.clone());
                    *ty = Some(candidate);
                }
            }
        }
        Ok(())
    }

    pub(super) fn depends_on_parameter_requirements(&self, expr: &TypedExpr) -> bool {
        if self.parameter_requirements.is_empty() {
            return false;
        }
        match &expr.kind {
            ExprKind::Constructor(_) => false,
            ExprKind::Reference(id) => {
                self.parameter_requirements.contains_key(id)
                    || self.local_bindings.get(id).is_some_and(|binding| {
                        matches!(&binding.state, super::State::Checked(expr) if self.depends_on_parameter_requirements(expr))
                    })
            }
            ExprKind::Member { base, .. } => self.depends_on_parameter_requirements(base),
            ExprKind::Ascribed(inner) | ExprKind::Lambda { body: inner, .. } => {
                self.depends_on_parameter_requirements(inner)
            }
            ExprKind::Specialized { target, .. } => self.depends_on_parameter_requirements(target),
            ExprKind::Array(items) => items
                .iter()
                .any(|item| self.depends_on_parameter_requirements(item)),
            ExprKind::Match {
                arguments,
                branches,
                ..
            } => arguments
                .iter()
                .chain(branches)
                .any(|expr| self.depends_on_parameter_requirements(expr)),
            ExprKind::Body { result, bindings } => {
                self.depends_on_parameter_requirements(result)
                    || bindings.iter().any(|binding| self.depends_on_parameter_requirements(&binding.expr))
            }
            ExprKind::Call {
                callee, arguments, ..
            } => {
                self.depends_on_parameter_requirements(callee)
                    || arguments
                        .iter()
                        .any(|arg| self.depends_on_parameter_requirements(arg))
            }
        }
    }
}

pub(super) fn intersect(requirements: &[Type]) -> Option<Type> {
    let (first, rest) = requirements.split_first()?;
    let mut alternatives = Vec::new();
    collect_alternatives(&mut alternatives, first.clone());
    alternatives.retain(|candidate| {
        rest.iter()
            .all(|required| is_assignable(candidate, required))
    });
    match alternatives.len() {
        0 => None,
        1 => alternatives.pop(),
        _ => Some(Type::Union(alternatives)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        parse_from_str,
        semantics::{TypeId, TypeTarget, check_bindings},
    };

    fn named(index: usize) -> Type {
        Type::Named {
            target: TypeTarget::Declaration(TypeId(index)),
            arguments: vec![],
        }
    }

    #[test]
    fn a_requirement_propagates_across_multiple_calls_in_either_source_order() {
        let prefix = "type Width: {}\ndraw: [Width] Width\nsame<T>: [T, T] T\n";
        for body in [
            "*(same(y, z), same(x, y), draw(x))",
            "*(draw(x), same(y, x), same(z, y))",
        ] {
            let module = parse_from_str(&format!("{prefix}render = [x, y, z] {body}")).unwrap();
            assert_eq!(
                check_bindings(&module).unwrap().bindings[2].ty(),
                &Type::Function {
                    parameters: vec![named(0), named(0), named(0)],
                    result: Box::new(Type::Array(Box::new(named(0)))),
                }
            );
        }
    }

    #[test]
    fn linked_parameters_narrow_to_the_common_alternatives() {
        let module = parse_from_str(
            "type Width: {}
             type Height: {}
             type Depth: {}
             draw: [Width | Height] Height
             measure: [Height | Depth] Height
             same<T>: [T, T] T
             render = [x, y] *(draw(x), measure(y), same(x, y))",
        )
        .unwrap();
        assert_eq!(
            check_bindings(&module).unwrap().bindings[3].ty(),
            &Type::Function {
                parameters: vec![named(1), named(1)],
                result: Box::new(Type::Array(Box::new(named(1)))),
            }
        );
    }

    #[test]
    fn a_concrete_argument_can_fix_a_wider_type_argument() {
        let module = parse_from_str(
            "type Width: {}
             type Height: {}
             draw: [Width] Width
             same<T>: [T, T] T
             source: Width | Height
             render = [x] *(draw(x), same(x, source))",
        )
        .unwrap();
        assert_eq!(
            check_bindings(&module).unwrap().bindings[3].ty(),
            &Type::Function {
                parameters: vec![named(0)],
                result: Box::new(Type::Array(Box::new(Type::Union(vec![named(0), named(1)])))),
            }
        );
    }

    #[test]
    fn a_constraint_cycle_without_any_type_information_stays_unresolved() {
        let text = "same<T>: [T, T] T\nf = [x, y] *(same(x, y), same(y, x))";
        let module = parse_from_str(text).unwrap();
        assert_eq!(
            check_bindings(&module),
            Err(CheckError::CannotInferParameter {
                name: "x".into(),
                cursor: Some(Cursor::default().advanced("same<T>: [T, T] T\nf = [".chars())),
            })
        );
    }

    #[test]
    fn a_requirement_can_pass_into_a_nested_lambda() {
        let module = parse_from_str(
            "type Width: {}
             draw: [Width] Width
             link<T>: [T, *T] T
             render = [x] [y] *(draw(x), link(x, y))",
        )
        .unwrap();
        let array = Type::Array(Box::new(named(0)));
        assert_eq!(
            check_bindings(&module).unwrap().bindings[2].ty(),
            &Type::Function {
                parameters: vec![named(0)],
                result: Box::new(Type::Function {
                    parameters: vec![array.clone()],
                    result: Box::new(array),
                }),
            }
        );
    }
}
