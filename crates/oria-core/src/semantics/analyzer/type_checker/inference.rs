use super::{
    CheckError, ExprKind, Type, TypeChecker, TypedExpr, ValueId, collect_alternatives,
    is_assignable, same_type,
};
use crate::{Cursor, syntax};

#[derive(Default)]
pub(super) struct ParameterRequirements {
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
        Err(CheckError::CannotInferParameter {
            name: name.as_str().into(),
            cursor,
        })
    }
}

impl<'a> TypeChecker<'a, '_> {
    pub(super) fn check_parameter_scope<T>(
        &mut self,
        declarations: &[syntax::Attributed<syntax::Parameter>],
        parameters: &[ValueId],
        parameter_types: &mut [Option<Type>],
        mut check: impl FnMut(&mut Self) -> Result<T, CheckError>,
    ) -> Result<T, CheckError> {
        let available =
            super::super::name_resolver::resolve_bounds(&self.type_scope(), self.contracts, 0)?;
        for (ty, parameter) in parameter_types.iter().zip(declarations) {
            if let Some(ty) = ty {
                self.validate_type(ty, &available, parameter.item.name.cursor)?;
            }
        }
        for (&id, ty) in parameters.iter().zip(parameter_types.iter()) {
            if let Some(ty) = ty {
                self.local_types.insert(id, ty.clone());
            }
        }
        let unresolved: Vec<_> = parameters
            .iter()
            .zip(parameter_types.iter())
            .zip(declarations)
            .filter_map(|((&id, ty), parameter)| ty.is_none().then_some((id, &parameter.item.name)))
            .collect();
        for &(id, _) in &unresolved {
            self.parameter_requirements
                .insert(id, ParameterRequirements::default());
        }
        let result = check(self);
        let result = if let Some(&(_, name)) = unresolved.first()
            && (result.is_ok() || result.as_ref().is_err_and(CheckError::needs_expected_type))
        {
            let conflict = unresolved.iter().find_map(|(id, parameter)| {
                let requirements = &self.parameter_requirements[id].required;
                if requirements.is_empty() || intersect(requirements).is_some() {
                    return None;
                }
                Some(CheckError::ConflictingParameterRequirements {
                    name: parameter.as_str().into(),
                    requirements: requirements.iter().map(|ty| self.describe(ty)).collect(),
                    cursor: parameter.cursor,
                })
            });
            Err(
                conflict.unwrap_or_else(|| CheckError::CannotInferParameter {
                    name: name.as_str().into(),
                    cursor: name.cursor,
                }),
            )
        } else {
            result
        };
        for id in parameters {
            self.local_types.remove(id);
            self.parameter_requirements.remove(id);
        }
        result
    }

    pub(super) fn depends_on_parameter_requirements(&self, expr: &TypedExpr) -> bool {
        if self.parameter_requirements.is_empty() {
            return false;
        }
        match &expr.kind {
            ExprKind::Constructor(_) | ExprKind::ParseLiteral { .. } | ExprKind::ContractFunction(_) => {
                false
            }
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
            ExprKind::Specialized { target, .. }
            | ExprKind::ContractCall { receiver: target, .. }
            | ExprKind::WithContracts { target, .. } => self.depends_on_parameter_requirements(target),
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
    use super::super::check_bindings;
    use super::*;
    use crate::{
        parse_from_str,
        semantics::{TypeId, TypeTarget},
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
