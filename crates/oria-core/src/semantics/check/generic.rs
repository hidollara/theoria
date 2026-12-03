use super::{
    CheckError, Checker, ExprKind, TypedExpr, ValueTarget, expression_cursor, inference::intersect,
    is_assignable, same_type, upper_bound,
};
use crate::{
    Cursor,
    semantics::{ResolveError, Type, TypeTarget, ValueId},
    syntax,
};
use std::ptr;

#[derive(Default)]
struct Candidates {
    inputs: Vec<(Type, Option<Cursor>)>,
    provisional: Vec<Type>,
    result: Vec<Type>,
}

pub(super) struct CallTypeParameters<'a> {
    pub(super) fixed: &'a [Type],
    pub(super) inferred: &'a [syntax::TypeParameter],
}

fn enclosing_arguments(count: usize) -> Vec<Type> {
    (0..count)
        .map(|index| Type::Named {
            target: TypeTarget::Parameter(index),
            arguments: vec![],
        })
        .collect()
}

impl<'a> Checker<'a, '_> {
    pub(super) fn infer_generic_call(
        &mut self,
        id: ValueId,
        reference: &syntax::NameReference,
        arguments: &'a [syntax::Expr],
        expected: Option<&Type>,
        cursor: Option<Cursor>,
    ) -> Result<TypedExpr, CheckError> {
        let (target, parameters, enclosing) = self.generic_reference(id, cursor)?;
        self.infer_instantiated_call(
            target,
            CallTypeParameters {
                fixed: &enclosing_arguments(enclosing),
                inferred: parameters,
            },
            reference,
            arguments,
            expected,
            cursor,
        )
    }

    pub(super) fn infer_specialized_reference(
        &mut self,
        reference: &syntax::NameReference,
        expected: Option<&Type>,
        cursor: Option<Cursor>,
    ) -> Result<TypedExpr, CheckError> {
        let (target, parameters, enclosing) =
            match self.value_targets[&ptr::from_ref(&reference.name)] {
                ValueTarget::Binding(id)
                    if self
                        .binding(id)
                        .is_some_and(|binding| !binding.parameters.is_empty()) =>
                {
                    self.generic_reference(id, cursor)?
                }
                ValueTarget::Binding(_) => {
                    return Err(CheckError::Unsupported {
                        construct: "type arguments on a non-generic value",
                        cursor,
                    });
                }
                ValueTarget::Constructor(id, parameters) => {
                    (self.constructor(id, parameters, cursor)?, parameters, 0)
                }
            };
        let enclosing = enclosing_arguments(enclosing);
        let type_arguments = self.specialize_type_arguments(
            reference,
            CallTypeParameters {
                fixed: &enclosing,
                inferred: parameters,
            },
            &target.ty,
            expected,
            cursor,
        )?;
        let substitutions = enclosing
            .into_iter()
            .chain(type_arguments.iter().cloned())
            .collect::<Vec<_>>();
        Ok(TypedExpr {
            ty: substitute(&target.ty, &substitutions),
            kind: ExprKind::Specialized {
                target: Box::new(target),
                type_arguments,
            },
        })
    }

    fn generic_reference(
        &mut self,
        id: ValueId,
        cursor: Option<Cursor>,
    ) -> Result<(TypedExpr, &'a [syntax::TypeParameter], usize), CheckError> {
        let binding = self
            .binding(id)
            .expect("a resolved generic binding is in scope");
        let type_parameters = binding.parameters;
        let enclosing = binding.enclosing_type_parameters.len();
        Ok((
            TypedExpr {
                ty: self.infer_binding(id, cursor)?,
                kind: ExprKind::Reference(id),
            },
            type_parameters,
            enclosing,
        ))
    }

    fn explicit_type_arguments(
        &self,
        reference: &syntax::NameReference,
        count: usize,
        cursor: Option<Cursor>,
    ) -> Result<Option<Vec<Option<Type>>>, CheckError> {
        let Some(explicit) = &reference.type_arguments else {
            return Ok(None);
        };
        if explicit.len() != count {
            return Err(CheckError::Resolve(ResolveError::TypeArgumentCount {
                name: reference.name.as_str().into(),
                expected: count,
                actual: explicit.len(),
                cursor,
            }));
        }
        explicit
            .iter()
            .map(|argument| match argument {
                syntax::TypeArgument::Type(ty) => self.resolve_annotation(ty).map(Some),
                syntax::TypeArgument::Bottom => Ok(Some(Type::Union(vec![]))),
                syntax::TypeArgument::Infer(_) => Ok(None),
            })
            .collect::<Result<_, _>>()
            .map(Some)
    }

    pub(super) fn specialize_type_arguments(
        &self,
        reference: &syntax::NameReference,
        parameters: CallTypeParameters<'_>,
        actual: &Type,
        expected: Option<&Type>,
        cursor: Option<Cursor>,
    ) -> Result<Vec<Type>, CheckError> {
        let count = parameters.inferred.len();
        let explicit = match self.explicit_type_arguments(reference, count, cursor)? {
            Some(explicit) => explicit,
            None if count == 0 => return Ok(vec![]),
            None => {
                return Err(CheckError::Resolve(ResolveError::TypeArgumentCount {
                    name: reference.name.as_str().into(),
                    expected: count,
                    actual: 0,
                    cursor,
                }));
            }
        };
        let mut matches = Vec::new();
        if explicit.iter().any(Option::is_none)
            && let Some(expected) = expected
        {
            collect_candidates(actual, expected, parameters.fixed.len(), &mut matches);
        }
        explicit
            .into_iter()
            .zip(parameters.inferred)
            .enumerate()
            .map(|(index, (argument, parameter))| {
                if let Some(ty) = argument {
                    return Ok(ty);
                }
                let candidates = Candidates {
                    result: matches
                        .iter()
                        .filter(|(matched, _)| *matched == index)
                        .map(|(_, ty)| (*ty).clone())
                        .collect(),
                    ..Candidates::default()
                };
                self.select_type_argument(candidates, parameter, false, cursor)
            })
            .collect()
    }

    pub(super) fn infer_instantiated_call(
        &mut self,
        callee: TypedExpr,
        type_parameters: CallTypeParameters<'_>,
        reference: &syntax::NameReference,
        arguments: &'a [syntax::Expr],
        expected: Option<&Type>,
        cursor: Option<Cursor>,
    ) -> Result<TypedExpr, CheckError> {
        let Type::Function { parameters, result } = upper_bound(&callee.ty) else {
            return Err(CheckError::NotCallable {
                actual: self.describe(&callee.ty),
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
        let fixed = type_parameters.fixed.len();
        let explicit = self
            .explicit_type_arguments(reference, type_parameters.inferred.len(), cursor)?
            .unwrap_or_else(|| vec![None; type_parameters.inferred.len()]);
        let arguments_for_parameters = if explicit.iter().any(Option::is_none) {
            let mut candidates: Vec<_> = type_parameters
                .inferred
                .iter()
                .map(|_| Candidates::default())
                .collect();
            for ((argument, pattern), actual) in
                arguments.iter().zip(parameters).zip(&mut actual_arguments)
            {
                if !has_parameter(pattern, fixed) {
                    continue;
                }
                match self.infer_expr(argument, None, cursor) {
                    Ok(expr) => {
                        let mut matches = Vec::new();
                        collect_candidates(pattern, &expr.ty, fixed, &mut matches);
                        if self.depends_on_parameter_requirements(&expr) {
                            for (index, ty) in matches {
                                candidates[index].provisional.push(ty.clone());
                            }
                        } else {
                            let cursor = expression_cursor(argument).or(cursor);
                            for (index, ty) in matches {
                                candidates[index].inputs.push((ty.clone(), cursor));
                            }
                            *actual = Some(expr);
                        }
                    }
                    // The expression can be checked once another argument or the result fixes its type.
                    Err(error) if error.needs_expected_type() => {}
                    Err(error) => return Err(error),
                }
            }
            if let Some(expected) = expected {
                let mut matches = Vec::new();
                collect_candidates(result, expected, fixed, &mut matches);
                for (index, ty) in matches {
                    candidates[index].result.push(ty.clone());
                }
            }
            let result_is_parameter = matches!(
                result.as_ref(),
                Type::Named {
                    target: TypeTarget::Parameter(_),
                    ..
                }
            );
            candidates
                .into_iter()
                .zip(type_parameters.inferred)
                .zip(explicit)
                .map(|((candidates, parameter), argument)| {
                    argument.map_or_else(
                        || {
                            self.select_type_argument(
                                candidates,
                                parameter,
                                result_is_parameter,
                                cursor,
                            )
                        },
                        Ok,
                    )
                })
                .collect::<Result<Vec<_>, _>>()?
        } else {
            explicit.into_iter().flatten().collect()
        };
        let substitutions: Vec<_> = type_parameters
            .fixed
            .iter()
            .chain(&arguments_for_parameters)
            .cloned()
            .collect();
        let parameters: Vec<_> = parameters
            .iter()
            .map(|ty| substitute(ty, &substitutions))
            .collect();
        let checked_arguments = self.check_each(
            arguments.iter().zip(&parameters).zip(actual_arguments),
            |checker, ((argument, parameter), actual)| {
                if let Some(actual) = actual
                    && is_assignable(&actual.ty, parameter)
                {
                    Ok(actual)
                } else {
                    checker.infer_expr(argument, Some(parameter), cursor)
                }
            },
        )?;
        let result = substitute(result, &substitutions);
        Ok(TypedExpr {
            ty: result.clone(),
            kind: ExprKind::Call {
                callee: Box::new(TypedExpr {
                    ty: Type::Function {
                        parameters,
                        result: Box::new(result),
                    },
                    kind: callee.kind,
                }),
                type_arguments: arguments_for_parameters,
                arguments: checked_arguments,
            },
        })
    }

    fn select_type_argument(
        &self,
        mut candidates: Candidates,
        parameter: &syntax::TypeParameter,
        result_is_parameter: bool,
        cursor: Option<Cursor>,
    ) -> Result<Type, CheckError> {
        let conflict = |first: &Type, second: &Type, cursor| CheckError::ConflictingTypeArgument {
            parameter: parameter.name.as_str().into(),
            first: self.describe(first),
            second: self.describe(second),
            cursor,
        };
        let accepts_inputs = |ty| {
            candidates
                .inputs
                .iter()
                .all(|(input, _)| is_assignable(input, ty))
        };

        let result = candidates.result.first();
        if let Some(result) = result
            && !result_is_parameter
        {
            if let Some(other) = candidates
                .result
                .iter()
                .find(|other| !same_type(result, other))
            {
                return Err(conflict(result, other, cursor));
            }
            // The type argument is inside an invariant result type such as Box<T>.
            return Ok(result.clone());
        }
        if let Some((ty, _)) = candidates.inputs.iter().find(|(ty, _)| accepts_inputs(ty)) {
            return Ok(ty.clone());
        }
        if let Some(result) = result
            && accepts_inputs(result)
            && (!candidates.inputs.is_empty() || !matches!(result, Type::Union(_)))
        {
            return Ok(result.clone());
        }
        for (index, (other, cursor)) in candidates.inputs.iter().enumerate() {
            if let Some((first, _)) = candidates.inputs[..index]
                .iter()
                .find(|(first, _)| !is_assignable(first, other) && !is_assignable(other, first))
            {
                return Err(conflict(first, other, *cursor));
            }
        }

        if let Some(result) = result
            && !candidates.provisional.is_empty()
        {
            candidates.provisional.push(result.clone());
        }
        let mut provisional = candidates.provisional.into_iter();
        if let Some(mut bound) = provisional.next() {
            for required in provisional {
                let pair = [bound, required];
                bound = intersect(&pair).ok_or_else(|| conflict(&pair[0], &pair[1], cursor))?;
            }
            return Ok(bound);
        }
        Err(CheckError::CannotInferTypeArgument {
            parameter: parameter.name.as_str().into(),
            cursor,
        })
    }
}

fn collect_candidates<'a>(
    pattern: &Type,
    known: &'a Type,
    first: usize,
    candidates: &mut Vec<(usize, &'a Type)>,
) {
    match (pattern, known) {
        (
            Type::Named {
                target: TypeTarget::Parameter(index),
                ..
            },
            _,
        ) if *index >= first => candidates.push((*index - first, known)),
        (Type::Array(left), Type::Array(right)) => {
            collect_candidates(left, right, first, candidates)
        }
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
                collect_candidates(pattern, known, first, candidates);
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
                collect_candidates(pattern, known, first, candidates);
            }
            collect_candidates(left_result, right_result, first, candidates);
        }
        _ => {}
    }
}

pub(super) fn has_parameter(ty: &Type, first: usize) -> bool {
    let has_parameter = |ty| has_parameter(ty, first);
    match ty {
        Type::Named { target, arguments } => {
            matches!(target, TypeTarget::Parameter(index) if *index >= first)
                || arguments.iter().any(has_parameter)
        }
        Type::Array(element) => has_parameter(element),
        Type::Function { parameters, result } => {
            parameters.iter().any(has_parameter) || has_parameter(result)
        }
        Type::Union(items) => items.iter().any(has_parameter),
        Type::Match(ty) => ty.has_parameter(first),
    }
}

pub(super) fn substitute(ty: &Type, arguments: &[Type]) -> Type {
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
        Type::Match(ty) => ty.substitute(arguments),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_generic_definition_is_checked_once_and_called_at_distinct_types() {
        let module = crate::parse_from_str(
            "type Width: {} type Height: {}
             width: Width height: Height
             identity<T> = [x: T] x
             first = identity(width)
             second = identity(height)",
        )
        .unwrap();
        let checked = crate::semantics::check_bindings(&module).unwrap();
        assert_eq!(checked.bindings[3].ty(), checked.bindings[0].ty());
        assert_eq!(checked.bindings[4].ty(), checked.bindings[1].ty());
    }

    #[test]
    fn a_local_generic_definition_keeps_its_enclosing_type_parameters() {
        let module = crate::parse_from_str(
            "type Width: {} type Height: {}
             width: Width height: Height
             keep<T> = [item: T] (result) {
                 choose<U> = [other: U] item
                 result = choose(height)
             }
             result = keep(width)",
        )
        .unwrap();
        let checked = crate::semantics::check_bindings(&module).unwrap();
        assert_eq!(checked.bindings[3].ty(), checked.bindings[0].ty());
    }

    use super::super::tests::binding_types;
    use super::*;
    use crate::{
        parse_from_str,
        semantics::{BindingType, TypeId, check_bindings},
    };

    #[test]
    fn a_call_resolves_holes_from_arguments_and_the_expected_result() {
        let module = parse_from_str(
            "type Width: {} type Height: {}
             width: Width
             pick<T, Rest, Out>: [T | Rest, T] Out
             value = pick<_, !, _>(width, width): Height",
        )
        .unwrap();
        let checked = check_bindings(&module).unwrap();
        let crate::semantics::CheckedBindingBody::Definition(value) = &checked.bindings[2].body
        else {
            panic!("expected a binding definition");
        };
        let ExprKind::Ascribed(call) = &value.kind else {
            panic!("expected a type ascription");
        };
        let ExprKind::Call { type_arguments, .. } = &call.kind else {
            panic!("expected a function call");
        };
        assert_eq!(
            type_arguments,
            &[
                checked.bindings[0].ty().clone(),
                Type::Union(vec![]),
                value.ty.clone()
            ]
        );
    }

    #[test]
    fn a_bottom_remainder_can_be_fixed_while_the_mapper_supplies_other_arguments() {
        let module = parse_from_str(
            "type Width: {} type Height: {}
             width: Width
             toHeight: [Width] Height
             mapIf<T, Rest, Out> = [value: T | Rest, map: [T] Out]
                 ?(value)[[hit: T] map(hit), [rest] rest]
             value = mapIf<_, !, _>(width, toHeight)",
        )
        .unwrap();
        assert_eq!(
            check_bindings(&module).unwrap().bindings[3].ty(),
            &Type::Named {
                target: TypeTarget::Declaration(TypeId(1)),
                arguments: vec![],
            }
        );
    }

    #[test]
    fn a_reference_can_specialize_to_bottom_or_infer_from_its_expected_type() {
        let module = parse_from_str(
            "type Width: {}
             id<T>: [T] T
             bottom = id<!>
             inferred = id<_>: [Width] Width",
        )
        .unwrap();
        let checked = check_bindings(&module).unwrap();
        let bottom = Type::Union(vec![]);
        let width = Type::Named {
            target: TypeTarget::Declaration(TypeId(0)),
            arguments: vec![],
        };
        assert_eq!(
            checked.bindings[1].ty(),
            &Type::Function {
                parameters: vec![bottom.clone()],
                result: Box::new(bottom),
            }
        );
        assert_eq!(
            checked.bindings[2].ty(),
            &Type::Function {
                parameters: vec![width.clone()],
                result: Box::new(width),
            }
        );
    }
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
        for call in ["make()", "make<_>()"] {
            let prefix = "make<T>: [] T\nvalue = ";
            let module = parse_from_str(&format!("{prefix}{call}")).unwrap();
            assert_eq!(
                check_bindings(&module),
                Err(CheckError::CannotInferTypeArgument {
                    parameter: "T".into(),
                    cursor: Some(Cursor::default().advanced(prefix.chars())),
                })
            );
        }
    }

    #[test]
    fn a_later_input_can_supply_a_type_that_accepts_other_inputs() {
        let prefix = "type Width: {}\ntype Height: {}\nwidth: Width\nheight: Height\nwide: Width | Height\npick<T>: [T, T, T] T\n";
        for arguments in ["width, height, wide", "wide, height, width"] {
            let module = parse_from_str(&format!("{prefix}value = pick({arguments})")).unwrap();
            let named = |index| Type::Named {
                target: TypeTarget::Declaration(TypeId(index)),
                arguments: vec![],
            };
            assert_eq!(
                check_bindings(&module).unwrap().bindings[4].ty(),
                &Type::Union(vec![named(0), named(1)])
            );
        }
    }

    #[test]
    fn an_invariant_result_can_fix_a_type_argument_before_checking_inputs() {
        let module = parse_from_str(
            "type Width: {}
             type Height: {}
             type Box<T>: {}
             width: Width
             wrap<T>: [*T] Box<T>
             value = wrap(*(width)): Box<Width | Height>",
        )
        .unwrap();
        let named = |index| Type::Named {
            target: TypeTarget::Declaration(TypeId(index)),
            arguments: vec![],
        };
        assert_eq!(
            check_bindings(&module).unwrap().bindings[2].ty(),
            &Type::Named {
                target: TypeTarget::Declaration(TypeId(2)),
                arguments: vec![Type::Union(vec![named(0), named(1)])],
            }
        );
    }

    #[test]
    fn an_expected_union_alone_does_not_pick_a_generic_result() {
        let module = parse_from_str(
            "type Width: {}
             type Height: {}
             make<T>: [] T
             value = make(): Width | Height",
        )
        .unwrap();
        assert!(matches!(
            check_bindings(&module),
            Err(CheckError::CannotInferTypeArgument { parameter, .. }) if parameter.as_ref() == "T"
        ));
    }
}
#[test]
fn explicit_type_arguments_turn_generic_functions_and_constructors_into_values() {
    let module = crate::parse_from_str(
        "type Width: {} type Box<T> = [item: T] {}
             identity<T>: [T] T
             width: Width
             copy = identity<Width>
             make = Box<Width>
             result = make(copy(width))",
    )
    .unwrap();
    let result = crate::semantics::check_bindings(&module).unwrap();
    let width = Type::Named {
        target: TypeTarget::Declaration(crate::semantics::TypeId(0)),
        arguments: vec![],
    };
    let boxed = Type::Named {
        target: TypeTarget::Declaration(crate::semantics::TypeId(1)),
        arguments: vec![width.clone()],
    };
    assert_eq!(
        result.bindings[2].ty(),
        &Type::Function {
            parameters: vec![width.clone()],
            result: Box::new(width.clone()),
        }
    );
    assert_eq!(
        result.bindings[3].ty(),
        &Type::Function {
            parameters: vec![width],
            result: Box::new(boxed.clone()),
        }
    );
    assert_eq!(result.bindings[4].ty(), &boxed);
}
