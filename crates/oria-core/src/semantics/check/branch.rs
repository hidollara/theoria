use super::{
    CheckError, Checker, ExprKind, Type, TypedExpr, collect_alternatives, expression_cursor,
    is_assignable,
};
use crate::{Cursor, syntax};

// Each region contains all combinations of one alternative from each input.
type InputRegion = Vec<Vec<Type>>;

impl<'a> Checker<'a, '_> {
    pub(super) fn infer_match(
        &mut self,
        arguments: &'a [syntax::Expr],
        branches: &'a [syntax::Lambda],
        expected: Option<&Type>,
        cursor: Option<Cursor>,
    ) -> Result<TypedExpr, CheckError> {
        let arguments = self.check_each(arguments, |checker, argument| {
            checker.infer_expr(argument, None, cursor)
        })?;
        let inputs: InputRegion = arguments
            .iter()
            .map(|arg| {
                let mut alternatives = Vec::new();
                collect_alternatives(&mut alternatives, arg.ty.clone());
                alternatives
            })
            .collect();
        let mut remaining = Vec::new();
        if inputs.iter().all(|alternatives| !alternatives.is_empty()) {
            remaining.push(inputs);
        }
        let mut checked_branches = Vec::new();
        let mut unreachable_branches = Vec::new();
        let mut results = Vec::new();
        let mut pending = None;
        for branch in branches {
            let branch_cursor = branch
                .parameters
                .first()
                .and_then(|parameter| parameter.item.name.cursor)
                .or_else(|| expression_cursor(&branch.body))
                .or(cursor);
            if arguments.len() != branch.parameters.len() {
                return Err(CheckError::ArgumentCount {
                    expected: arguments.len(),
                    actual: branch.parameters.len(),
                    cursor: branch_cursor,
                });
            }
            let constraints = branch
                .parameters
                .iter()
                .map(|parameter| {
                    parameter
                        .item
                        .ty
                        .as_ref()
                        .map(|ty| self.resolve_annotation(ty))
                        .transpose()
                })
                .collect::<Result<Vec<_>, _>>()?;
            let mut matched = None;
            let mut unmatched = Vec::new();
            for region in remaining {
                if let Some(intersection) = split_region(region, &constraints, &mut unmatched) {
                    let parameters =
                        matched.get_or_insert_with(|| vec![Vec::new(); constraints.len()]);
                    for (parameter, alternatives) in parameters.iter_mut().zip(intersection) {
                        for ty in alternatives {
                            collect_alternatives(parameter, ty);
                        }
                    }
                }
            }
            remaining = unmatched;
            let Some(matched) = matched else {
                unreachable_branches.push(branch_cursor);
                continue;
            };
            let parameters: Vec<_> = branch
                .parameters
                .iter()
                .map(|parameter| self.local_id(&parameter.item.name))
                .collect();
            let mut parameter_types: Vec<_> = matched
                .into_iter()
                .map(|alternatives| Some(union(alternatives)))
                .collect();
            let body = self.check_parameter_scope(
                &branch.parameters,
                &parameters,
                &mut parameter_types,
                |checker| checker.infer_expr(&branch.body, expected, branch_cursor),
            );
            let body = match body {
                Ok(body) => body,
                Err(error)
                    if !self.parameter_requirements.is_empty() && error.needs_expected_type() =>
                {
                    pending.get_or_insert(error);
                    continue;
                }
                Err(error) => return Err(error),
            };
            collect_alternatives(&mut results, body.ty.clone());
            checked_branches.push(TypedExpr {
                ty: Type::Function {
                    parameters: parameter_types.into_iter().map(Option::unwrap).collect(),
                    result: Box::new(body.ty.clone()),
                },
                kind: ExprKind::Lambda {
                    parameters,
                    body: Box::new(body),
                },
            });
        }
        if let Some(error) = pending {
            return Err(error);
        }
        if let Some(region) = remaining.into_iter().next() {
            return Err(CheckError::UncoveredMatchInputs {
                inputs: region
                    .into_iter()
                    .map(|alternatives| self.describe(&union(alternatives)))
                    .collect(),
                cursor,
            });
        }
        Ok(TypedExpr {
            ty: union(results),
            kind: ExprKind::Match {
                arguments,
                branches: checked_branches,
                unreachable_branches,
            },
        })
    }
}

fn union(mut alternatives: Vec<Type>) -> Type {
    if alternatives.len() == 1 {
        alternatives.pop().expect("one alternative")
    } else {
        Type::Union(alternatives)
    }
}

fn split_region(
    region: InputRegion,
    constraints: &[Option<Type>],
    unmatched: &mut Vec<InputRegion>,
) -> Option<InputRegion> {
    let mut intersection = Vec::with_capacity(region.len());
    let mut outside = Vec::with_capacity(region.len());
    for (alternatives, constraint) in region.iter().zip(constraints) {
        let (inside, rest): (Vec<_>, Vec<_>) = alternatives.iter().cloned().partition(|ty| {
            constraint
                .as_ref()
                .is_none_or(|constraint| is_assignable(ty, constraint))
        });
        if inside.is_empty() {
            unmatched.push(region);
            return None;
        }
        intersection.push(inside);
        outside.push(rest);
    }
    // Partition the remainder by the first input slot that fails the constraint.
    for (slot, alternatives) in outside.into_iter().enumerate() {
        if !alternatives.is_empty() {
            let mut rest = intersection[..slot].to_vec();
            rest.push(alternatives);
            rest.extend_from_slice(&region[slot + 1..]);
            unmatched.push(rest);
        }
    }
    Some(intersection)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        parse_from_str,
        semantics::{
            CheckWarning, CheckedBindingBody, TypeId, TypeTarget, ValueId, check_bindings,
        },
    };

    fn named(index: usize) -> Type {
        Type::Named {
            target: TypeTarget::Declaration(TypeId(index)),
            arguments: vec![],
        }
    }

    #[test]
    fn an_exhaustive_match_joins_the_types_of_its_branches() {
        let module = parse_from_str(
            "type Panel: {} type ReadError: {} type Canvas: {}
             source: Panel | ReadError
             draw: [Panel] Canvas
             result = ?(source)[[item: Panel] draw(item), [error] error]",
        )
        .unwrap();
        let checked = check_bindings(&module).unwrap();
        let CheckedBindingBody::Definition(result) = &checked.bindings[2].body else {
            panic!("expected a definition");
        };
        let panel = named(0);
        let read_error = named(1);
        let canvas = named(2);
        let reference = |id, ty| TypedExpr {
            ty,
            kind: ExprKind::Reference(ValueId(id)),
        };
        let draw = Type::Function {
            parameters: vec![panel.clone()],
            result: Box::new(canvas.clone()),
        };
        assert_eq!(
            *result,
            TypedExpr {
                ty: Type::Union(vec![canvas.clone(), read_error.clone()]),
                kind: ExprKind::Match {
                    arguments: vec![reference(
                        0,
                        Type::Union(vec![panel.clone(), read_error.clone()])
                    )],
                    branches: vec![
                        TypedExpr {
                            ty: draw.clone(),
                            kind: ExprKind::Lambda {
                                parameters: vec![ValueId(3)],
                                body: Box::new(TypedExpr {
                                    ty: canvas,
                                    kind: ExprKind::Call {
                                        callee: Box::new(reference(1, draw)),
                                        type_arguments: vec![],
                                        arguments: vec![reference(3, panel)],
                                    },
                                }),
                            },
                        },
                        TypedExpr {
                            ty: Type::Function {
                                parameters: vec![read_error.clone()],
                                result: Box::new(read_error.clone()),
                            },
                            kind: ExprKind::Lambda {
                                parameters: vec![ValueId(4)],
                                body: Box::new(reference(4, read_error)),
                            },
                        }
                    ],
                    unreachable_branches: vec![],
                },
            }
        );
    }

    #[test]
    fn a_single_input_requires_a_branch_for_each_alternative() {
        let module = parse_from_str(
            "type A: {} type B: {}
             value: A | B
             result = ?(value)[[x: A] x]",
        )
        .unwrap();
        assert!(matches!(
            check_bindings(&module),
            Err(CheckError::UncoveredMatchInputs { inputs, .. }) if inputs == ["B"]
        ));
    }

    #[test]
    fn a_later_branch_sees_only_combinations_that_reach_it() {
        let module = parse_from_str(
            "type A: {} type B: {} type C: {} type D: {}
             left: A | B
             right: C | D
             fromD: [D] A
             fromB: [B] A
             result = ?(left, right)[
                 [x: A, y: C] x,
                 [x: A, y] fromD(y),
                 [x, y] fromB(x),
             ]",
        )
        .unwrap();
        assert_eq!(check_bindings(&module).unwrap().bindings[4].ty(), &named(0));
    }

    #[test]
    fn covering_each_input_in_isolation_does_not_cover_all_combinations() {
        let module = parse_from_str(
            "type A: {} type B: {}
             value: A | B
             result = ?(value, value)[[x: A, y: A] x, [x: B, y: B] x]",
        )
        .unwrap();
        let error = check_bindings(&module).unwrap_err();
        assert!(matches!(
            error,
            CheckError::UncoveredMatchInputs { inputs, .. } if inputs == ["B", "A"]
        ));
    }

    #[test]
    fn unreachable_branches_warn_without_adding_result_types() {
        let text = "type A: {} type B: {}
             value: A
             result = ?(value)[[outside: B] outside, [x] x, [shadowed: A] shadowed]";
        let module = parse_from_str(text).unwrap();
        let checked = check_bindings(&module).unwrap();
        assert_eq!(checked.bindings[1].ty(), &named(0));
        let warning = |name| CheckWarning::UnreachableBranch {
            path: None,
            cursor: Some(Cursor::default().advanced(text[..text.find(name).unwrap()].chars())),
        };
        assert_eq!(checked.warnings, [warning("outside"), warning("shadowed")]);
    }

    #[test]
    fn the_expected_type_flows_into_a_branch_body() {
        let module = parse_from_str(
            "type A: {}
             value: A
             result = (?(value)[[x] *()]): *A",
        )
        .unwrap();
        assert_eq!(
            check_bindings(&module).unwrap().bindings[1].ty(),
            &Type::Array(Box::new(named(0))),
        );
    }
}
