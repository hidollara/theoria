use super::{CheckError, Checker, ExprKind, State, TypedExpr, expression_cursor, same_type};
use crate::{
    Cursor,
    semantics::{ResolveError, Type, TypeTarget, ValueId, resolve_type},
    syntax,
};

impl Checker<'_> {
    pub(super) fn infer_generic_call(
        &mut self,
        id: ValueId,
        reference: &syntax::NameReference,
        arguments: &[syntax::Expr],
        expected: Option<&Type>,
        cursor: Option<Cursor>,
    ) -> Result<TypedExpr, CheckError> {
        let binding = &self.bindings[id.0];
        let type_parameters = binding.parameters;
        if type_parameters
            .iter()
            .any(|parameter| !parameter.bounds.is_empty())
        {
            return Err(CheckError::Unsupported {
                construct: "generic bindings with contract bounds",
                cursor,
            });
        }
        let State::Declared(signature) = &binding.state else {
            return Err(CheckError::Unsupported {
                construct: "generic value definitions",
                cursor,
            });
        };
        let Type::Function { parameters, result } = signature.clone() else {
            return Err(CheckError::NotCallable {
                actual: self.describe(signature),
                cursor,
            });
        };
        if parameters.len() != arguments.len() {
            return Err(CheckError::ArgumentCount {
                expected: parameters.len(),
                actual: arguments.len(),
                cursor,
            });
        }

        let mut actual_arguments: Vec<_> = (0..arguments.len()).map(|_| None).collect();
        let substitutions = if let Some(explicit) = &reference.type_arguments {
            if explicit.len() != type_parameters.len() {
                return Err(CheckError::Resolve(ResolveError::TypeArgumentCount {
                    name: reference.name.as_str().into(),
                    expected: type_parameters.len(),
                    actual: explicit.len(),
                    cursor,
                }));
            }
            explicit
                .iter()
                .map(|ty| {
                    resolve_type(ty, &[], self.scope, &self.types.declarations, &[])
                        .map_err(CheckError::Resolve)
                })
                .collect::<Result<Vec<_>, _>>()?
        } else {
            let mut candidates = vec![None; type_parameters.len()];
            for ((argument, pattern), actual) in
                arguments.iter().zip(&parameters).zip(&mut actual_arguments)
            {
                if !has_parameter(pattern) {
                    continue;
                }
                match self.infer_expr(argument, None, cursor) {
                    Ok(expr) => {
                        self.add_candidates(
                            pattern,
                            &expr.ty,
                            &mut candidates,
                            type_parameters,
                            expression_cursor(argument).or(cursor),
                        )?;
                        *actual = Some(expr);
                    }
                    // The expression can be checked once another argument or the result fixes its type.
                    Err(
                        CheckError::CannotInferArrayElement { .. }
                        | CheckError::CannotInferLambdaParameter { .. }
                        | CheckError::CannotInferTypeArgument { .. },
                    ) => {}
                    Err(error) => return Err(error),
                }
            }
            if let Some(expected) = expected
                && !matches!(expected, Type::Union(_))
            {
                let mut result_candidates = vec![None; type_parameters.len()];
                self.add_candidates(
                    &result,
                    expected,
                    &mut result_candidates,
                    type_parameters,
                    cursor,
                )?;
                for (candidate, from_result) in candidates.iter_mut().zip(result_candidates) {
                    if candidate.is_none() {
                        *candidate = from_result;
                    }
                }
            }
            candidates
                .into_iter()
                .zip(type_parameters)
                .map(|(candidate, parameter)| {
                    candidate.ok_or_else(|| CheckError::CannotInferTypeArgument {
                        parameter: parameter.name.as_str().into(),
                        cursor,
                    })
                })
                .collect::<Result<Vec<_>, _>>()?
        };
        let parameters: Vec<_> = parameters
            .iter()
            .map(|ty| substitute(ty, &substitutions))
            .collect();
        let mut checked_arguments = Vec::new();
        for ((argument, parameter), actual) in
            arguments.iter().zip(&parameters).zip(actual_arguments)
        {
            let checked = if let Some(actual) = actual {
                self.check_expected(
                    &actual.ty,
                    Some(parameter),
                    expression_cursor(argument).or(cursor),
                )?;
                actual
            } else {
                self.infer_expr(argument, Some(parameter), cursor)?
            };
            checked_arguments.push(checked);
        }
        let result = substitute(&result, &substitutions);
        Ok(TypedExpr {
            ty: result.clone(),
            kind: ExprKind::Call {
                callee: Box::new(TypedExpr {
                    ty: Type::Function {
                        parameters,
                        result: Box::new(result),
                    },
                    kind: ExprKind::Reference(id),
                }),
                type_arguments: substitutions,
                arguments: checked_arguments,
            },
        })
    }

    fn add_candidates(
        &self,
        pattern: &Type,
        actual: &Type,
        candidates: &mut [Option<Type>],
        parameters: &[syntax::TypeParameter],
        cursor: Option<Cursor>,
    ) -> Result<(), CheckError> {
        let mut matches = Vec::new();
        collect_candidates(pattern, actual, &mut matches);
        for (index, ty) in matches {
            if let Some(previous) = &candidates[index] {
                if !same_type(previous, ty) {
                    return Err(CheckError::ConflictingTypeArgument {
                        parameter: parameters[index].name.as_str().into(),
                        first: self.describe(previous),
                        second: self.describe(ty),
                        cursor,
                    });
                }
            } else {
                candidates[index] = Some(ty.clone());
            }
        }
        Ok(())
    }
}

fn collect_candidates<'a>(
    pattern: &Type,
    known: &'a Type,
    candidates: &mut Vec<(usize, &'a Type)>,
) {
    match (pattern, known) {
        (
            Type::Named {
                target: TypeTarget::Parameter(index),
                ..
            },
            _,
        ) => candidates.push((*index, known)),
        (Type::Array(left), Type::Array(right)) => collect_candidates(left, right, candidates),
        (
            Type::Named {
                target: left,
                arguments: left_arguments,
            },
            Type::Named {
                target: right,
                arguments: right_arguments,
            },
        ) if left == right && left_arguments.len() == right_arguments.len() => {
            for (pattern, known) in left_arguments.iter().zip(right_arguments) {
                collect_candidates(pattern, known, candidates);
            }
        }
        (
            Type::Function {
                parameters: left,
                result: left_result,
            },
            Type::Function {
                parameters: right,
                result: right_result,
            },
        ) if left.len() == right.len() => {
            for (pattern, known) in left.iter().zip(right) {
                collect_candidates(pattern, known, candidates);
            }
            collect_candidates(left_result, right_result, candidates);
        }
        _ => {}
    }
}

fn has_parameter(ty: &Type) -> bool {
    match ty {
        Type::Named { target, arguments } => {
            matches!(target, TypeTarget::Parameter(_)) || arguments.iter().any(has_parameter)
        }
        Type::Array(element) => has_parameter(element),
        Type::Function { parameters, result } => {
            parameters.iter().any(has_parameter) || has_parameter(result)
        }
        Type::Union(items) => items.iter().any(has_parameter),
    }
}

fn substitute(ty: &Type, arguments: &[Type]) -> Type {
    let many = |types: &[Type]| types.iter().map(|ty| substitute(ty, arguments)).collect();
    match ty {
        Type::Named {
            target: TypeTarget::Parameter(index),
            ..
        } => arguments[*index].clone(),
        Type::Named { target, arguments } => Type::Named {
            target: *target,
            arguments: many(arguments),
        },
        Type::Array(element) => Type::Array(Box::new(substitute(element, arguments))),
        Type::Function { parameters, result } => Type::Function {
            parameters: many(parameters),
            result: Box::new(substitute(result, arguments)),
        },
        Type::Union(items) => Type::Union(many(items)),
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::binding_types;
    use super::*;
    use crate::{
        parse_from_str,
        semantics::{BindingType, TypeId, check_bindings},
    };

    #[test]
    fn type_arguments_can_come_from_the_result_inputs_or_explicit_arguments() {
        let module = parse_from_str(
            "type Width: {}
             source: Width
             make<T>: [] T
             id<T>: [T] T
             fromResult = make(): Width
             fromInput = id(source)
             explicit = make<Width>()",
        )
        .unwrap();
        let width = |name: &str| BindingType {
            name: name.into(),
            ty: Type::Named {
                target: TypeTarget::Declaration(TypeId(0)),
                arguments: vec![],
            },
        };
        assert_eq!(
            &binding_types(&module)[3..],
            [width("fromResult"), width("fromInput"), width("explicit")]
        );
    }

    #[test]
    fn a_later_argument_can_supply_the_expected_type_of_an_empty_array() {
        let module = parse_from_str(
            "type Width: {}
             source: Width
             pick<T>: [*T, T] T
             value = pick(*(), source)",
        )
        .unwrap();
        assert_eq!(
            binding_types(&module)[2],
            BindingType {
                name: "value".into(),
                ty: Type::Named {
                    target: TypeTarget::Declaration(TypeId(0)),
                    arguments: vec![],
                },
            }
        );
    }

    #[test]
    fn one_call_can_use_both_an_argument_and_the_expected_result() {
        let module = parse_from_str(
            "type Width: {}
             type Height: {}
             width: Width
             pick<T, U>: [T, *U] U
             value = pick(width, *()): Height",
        )
        .unwrap();
        let checked = check_bindings(&module).unwrap();
        let named = |index| Type::Named {
            target: TypeTarget::Declaration(TypeId(index)),
            arguments: vec![],
        };
        let width = named(0);
        let height = named(1);
        let heights = Type::Array(Box::new(height.clone()));
        assert_eq!(
            checked.binding(ValueId(2)).unwrap(),
            &crate::semantics::CheckedBinding {
                name: "value".into(),
                body: crate::semantics::CheckedBindingBody::Definition(TypedExpr {
                    ty: height.clone(),
                    kind: ExprKind::Ascribed(Box::new(TypedExpr {
                        ty: height.clone(),
                        kind: ExprKind::Call {
                            callee: Box::new(TypedExpr {
                                ty: Type::Function {
                                    parameters: vec![width.clone(), heights.clone()],
                                    result: Box::new(height.clone()),
                                },
                                kind: ExprKind::Reference(ValueId(1)),
                            }),
                            type_arguments: vec![width.clone(), height],
                            arguments: vec![
                                TypedExpr {
                                    ty: width,
                                    kind: ExprKind::Reference(ValueId(0))
                                },
                                TypedExpr {
                                    ty: heights,
                                    kind: ExprKind::Array(vec![])
                                },
                            ],
                        },
                    })),
                }),
            }
        );
    }

    #[test]
    fn conflicting_arguments_do_not_pick_a_type_by_argument_order() {
        let text = "type Width: {}\ntype Height: {}\nwidth: Width\nheight: Height\npick<T>: [T, T] T\nvalue = pick(width, height)";
        let module = parse_from_str(text).unwrap();
        assert_eq!(
            check_bindings(&module),
            Err(CheckError::ConflictingTypeArgument {
                parameter: "T".into(),
                first: "Width".into(),
                second: "Height".into(),
                cursor: Some(
                    Cursor::default().advanced(text[..text.rfind("height").unwrap()].chars())
                ),
            })
        );
    }

    #[test]
    fn a_call_without_a_type_hint_reports_the_unresolved_parameter() {
        let text = "make<T>: [] T\nvalue = make()";
        let module = parse_from_str(text).unwrap();
        assert_eq!(
            check_bindings(&module),
            Err(CheckError::CannotInferTypeArgument {
                parameter: "T".into(),
                cursor: Some(Cursor::default().advanced("make<T>: [] T\nvalue = ".chars())),
            })
        );
    }
}
