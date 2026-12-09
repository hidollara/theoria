use super::expression::expression_cursor;
use super::{
    CheckError, ExprKind, Type, TypeChecker, TypedExpr, collect_alternatives, is_assignable,
    union_type,
};
use crate::{Cursor, syntax};

// Each region contains all combinations of one alternative from each input.
type InputRegion = Vec<Vec<Type>>;

fn input_regions(inputs: &[Type]) -> Vec<InputRegion> {
    let region: InputRegion = inputs
        .iter()
        .map(|ty| {
            let mut types = Vec::new();
            collect_alternatives(&mut types, ty.clone());
            types
        })
        .collect();
    if region.iter().all(|alternatives| !alternatives.is_empty()) {
        vec![region]
    } else {
        vec![]
    }
}

pub(super) enum BranchMatch {
    Matched(Vec<Type>),
    Shadowed,
    Incompatible,
}

pub(super) struct MatchCoverage {
    original: Vec<InputRegion>,
    remaining: Vec<InputRegion>,
}

impl MatchCoverage {
    pub(super) fn new(inputs: &[Type]) -> Self {
        let original = input_regions(inputs);
        let remaining = original.clone();
        Self {
            original,
            remaining,
        }
    }

    pub(super) fn select(&mut self, pattern: &[Option<Type>]) -> BranchMatch {
        if let Some(matched) = match_regions(&mut self.remaining, pattern) {
            BranchMatch::Matched(matched.into_iter().map(union_type).collect())
        } else if match_regions(&mut self.original.clone(), pattern).is_some() {
            BranchMatch::Shadowed
        } else {
            BranchMatch::Incompatible
        }
    }

    pub(super) fn exhaustive(&self) -> bool {
        self.remaining.is_empty()
    }
}

impl<'a> TypeChecker<'a, '_> {
    pub(super) fn infer_match(
        &mut self,
        arguments: &'a [syntax::Expr],
        branches: &'a [syntax::Lambda],
        expected: Option<&Type>,
        cursor: Option<Cursor>,
    ) -> Result<TypedExpr, CheckError> {
        let arguments = self.check_each(arguments, |checker, argument| {
            checker.check_expr(argument, None, cursor)
        })?;
        let inputs: Vec<_> = arguments.iter().map(|arg| arg.ty.clone()).collect();
        let mut coverage = MatchCoverage::new(&inputs);
        let mut branch_results = Vec::new();
        let mut checked_branches = Vec::new();
        let mut unreachable_branches = Vec::new();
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
                        .map(|ty| self.type_scope().resolve_annotation(ty))
                        .transpose()
                })
                .collect::<Result<Vec<_>, _>>()?;
            let matched = match coverage.select(&constraints) {
                BranchMatch::Matched(matched) => matched,
                BranchMatch::Shadowed => {
                    unreachable_branches.push(branch_cursor);
                    continue;
                }
                BranchMatch::Incompatible => {
                    return Err(CheckError::IncompatibleMatchBranch {
                        pattern: constraints
                            .iter()
                            .map(|ty| ty.as_ref().map_or("_".into(), |ty| self.describe(ty)))
                            .collect(),
                        inputs: inputs.iter().map(|ty| self.describe(ty)).collect(),
                        cursor: branch_cursor,
                    });
                }
            };
            let parameters: Vec<_> = branch
                .parameters
                .iter()
                .map(|parameter| self.local_id(&parameter.item.name))
                .collect();
            let mut parameter_types: Vec<_> = matched.into_iter().map(Some).collect();
            let body = self.check_parameter_scope(
                &branch.parameters,
                &parameters,
                &mut parameter_types,
                |checker| checker.check_expr(&branch.body, expected, branch_cursor),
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
            collect_alternatives(&mut branch_results, body.ty.clone());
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
        if let Some(region) = coverage.remaining.first() {
            return Err(CheckError::UncoveredMatchInputs {
                inputs: region
                    .iter()
                    .map(|alternatives| self.describe(&union_type(alternatives.clone())))
                    .collect(),
                cursor,
            });
        }
        let ty = union_type(branch_results);
        Ok(TypedExpr {
            ty,
            kind: ExprKind::Match {
                arguments,
                branches: checked_branches,
                unreachable_branches,
            },
        })
    }
}

fn match_regions(
    remaining: &mut Vec<InputRegion>,
    pattern: &[Option<Type>],
) -> Option<InputRegion> {
    let mut matched = None;
    for region in std::mem::take(remaining) {
        if let Some(intersection) = split_region(region, pattern, remaining) {
            let parameters = matched.get_or_insert_with(|| vec![Vec::new(); pattern.len()]);
            for (parameter, alternatives) in parameters.iter_mut().zip(intersection) {
                for ty in alternatives {
                    collect_alternatives(parameter, ty);
                }
            }
        }
    }
    matched
}

fn split_region(
    region: InputRegion,
    constraints: &[Option<Type>],
    unmatched: &mut Vec<InputRegion>,
) -> Option<InputRegion> {
    let mut intersection = Vec::with_capacity(region.len());
    let mut outside = Vec::with_capacity(region.len());
    for (alternatives, constraint) in region.iter().zip(constraints) {
        let (inside, rest) = match constraint {
            Some(constraint) => alternatives
                .iter()
                .cloned()
                .partition(|ty| is_assignable(ty, constraint)),
            None => (alternatives.clone(), vec![]),
        };
        if inside.is_empty() {
            unmatched.push(region);
            return None;
        }
        intersection.push(inside);
        outside.push(rest);
    }
    // Keep the cases where each input slot could be the first one to miss.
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
    use super::super::check_bindings;
    use super::*;
    use crate::{
        parse_from_str,
        semantics::{CheckWarning, CheckedBindingBody, TypeId, TypeTarget, ValueId},
    };

    fn named(index: usize) -> Type {
        Type::Named {
            target: TypeTarget::Declaration(TypeId(index)),
            arguments: vec![],
        }
    }

    #[test]
    fn a_concrete_branch_must_match_the_input_at_the_definition() {
        let text = "type A: {} type B: {}
             pick<T> = [x: T | A] ?(x)[[rest] rest, [unsupported: B] unsupported]";
        let module = parse_from_str(text).unwrap();
        assert_eq!(
            check_bindings(&module).unwrap_err(),
            CheckError::IncompatibleMatchBranch {
                pattern: vec!["B".into()],
                inputs: vec!["type parameter 1 | A".into()],
                cursor: Some(
                    Cursor::default().advanced(text[..text.find("unsupported").unwrap()].chars())
                ),
            }
        );
    }

    #[test]
    fn a_generic_match_types_its_residual_in_the_definition() {
        let module = parse_from_str(
            "type A: {} type B: {} type Z: {} type Box<T>: {}
             a: A b: B mixed: A | B z: Z
             wrap<T>: [T] Box<T>
             mapA<T> = [x: A | T] ?(x)[[v: A] z, [rest] rest]
             both = mapA(mixed)
             overlap = mapA<A>(a)
             nested = wrap(mapA(mixed))",
        )
        .unwrap();
        let checked = check_bindings(&module).unwrap();
        let CheckedBindingBody::Definition(TypedExpr {
            kind: ExprKind::Lambda { body, .. },
            ..
        }) = &checked.bindings[5].body
        else {
            panic!("expected a typed lambda");
        };
        let ExprKind::Match { branches, .. } = &body.kind else {
            panic!("expected a typed match");
        };
        let parameter = Type::Named {
            target: TypeTarget::Parameter(0),
            arguments: vec![],
        };
        assert_eq!(
            branches[1].ty,
            Type::Function {
                parameters: vec![parameter.clone()],
                result: Box::new(parameter),
            }
        );
        let combined = Type::Union(vec![named(2), named(1)]);
        assert!(checked.warnings.is_empty());
        assert_eq!(checked.bindings[6].ty(), &combined);
        assert_eq!(
            checked.bindings[7].ty(),
            &Type::Union(vec![named(2), named(0)])
        );
        assert_eq!(
            checked.bindings[8].ty(),
            &Type::Named {
                target: TypeTarget::Declaration(TypeId(3)),
                arguments: vec![combined],
            }
        );
    }

    #[test]
    fn a_generic_match_checks_the_remaining_combinations_of_multiple_inputs() {
        let module = parse_from_str(
            "type A: {} type B: {} type C: {} type Z: {}
             input: A | C other: B | C z: Z
             map<T> = [x: A | T, y: B | C] ?(x, y)[[v: A, w: B] z, [rest, other] rest]
             matched = map(input, other)",
        )
        .unwrap();
        let checked = check_bindings(&module).unwrap();
        assert_eq!(
            checked.bindings[4].ty(),
            &Type::Union(vec![named(3), named(2), named(0)]),
        );
    }

    #[test]
    fn a_generic_match_can_be_used_as_a_function_when_its_signature_is_known() {
        let module = parse_from_str(
            "type A: {} type Panel: { width: A }
             a: A draw: [A] Panel
             render<T> = [x: T] (?(x)[[v] draw])(a).width
             result = render(a)",
        )
        .unwrap();
        let checked = check_bindings(&module).unwrap();
        assert_eq!(checked.bindings[3].ty(), &named(0));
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
             result = ?(value)[[x] x, [shadowed: A] shadowed]";
        let module = parse_from_str(text).unwrap();
        let checked = check_bindings(&module).unwrap();
        assert_eq!(checked.bindings[1].ty(), &named(0));
        let warning = |name| CheckWarning::UnreachableBranch {
            cursor: Some(Cursor::default().advanced(text[..text.find(name).unwrap()].chars())),
        };
        assert_eq!(checked.warnings, [warning("shadowed")]);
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
