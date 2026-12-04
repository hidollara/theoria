use super::{
    CheckError, Checker, ExprKind, Type, TypedExpr, collect_alternatives, expression_cursor,
    generic::{has_parameter, references_parameter, substitute},
    is_assignable, same_type,
};
use crate::{Cursor, semantics::TypeTarget, syntax};

// Each region contains all combinations of one alternative from each input.
type InputRegion = Vec<Vec<Type>>;
type Pattern = Vec<Option<Type>>;

/// A match type that is evaluated once the input types and patterns are concrete.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MatchType {
    inputs: Vec<Type>,
    patterns: Vec<Pattern>,
    projection: Projection,
    upper: Type,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Projection {
    Parameter(usize),
    Result(Vec<Option<Type>>),
}

impl MatchType {
    pub(super) fn upper(&self) -> &Type {
        &self.upper
    }

    pub(super) fn references_parameter(&self, matches: &impl Fn(usize) -> bool) -> bool {
        references_parameter(&self.upper, matches)
            || self
                .inputs
                .iter()
                .any(|ty| references_parameter(ty, matches))
            || self
                .patterns
                .iter()
                .flatten()
                .flatten()
                .any(|ty| references_parameter(ty, matches))
            || matches!(&self.projection, Projection::Result(types)
                if types.iter().flatten().any(|ty| references_parameter(ty, matches)))
    }

    pub(super) fn substitute(&self, arguments: &[Type]) -> Type {
        let inputs: Vec<_> = self
            .inputs
            .iter()
            .map(|ty| substitute(ty, arguments))
            .collect();
        let patterns: Vec<Pattern> = self
            .patterns
            .iter()
            .map(|pattern| {
                pattern
                    .iter()
                    .map(|ty| ty.as_ref().map(|ty| substitute(ty, arguments)))
                    .collect()
            })
            .collect();
        let map_results = |types: &[Option<Type>]| {
            types
                .iter()
                .map(|ty| ty.as_ref().map(|ty| substitute(ty, arguments)))
                .collect()
        };
        if has_generic_patterns(&inputs, &patterns) {
            return Type::Match(Box::new(Self {
                inputs,
                patterns,
                projection: match &self.projection {
                    Projection::Parameter(index) => Projection::Parameter(*index),
                    Projection::Result(types) => Projection::Result(map_results(types)),
                },
                upper: substitute(&self.upper, arguments),
            }));
        }

        let mut remaining = input_regions(&inputs);
        let mut results = Vec::new();
        for (index, pattern) in patterns.iter().enumerate() {
            let matched = match_regions(&mut remaining, pattern);
            if let Some(matched) = matched {
                match &self.projection {
                    Projection::Parameter(parameter) if index + 1 == patterns.len() => {
                        return union(matched.into_iter().nth(*parameter).unwrap());
                    }
                    Projection::Parameter(_) => {}
                    Projection::Result(types) => {
                        if let Some(ty) = &types[index] {
                            collect_alternatives(&mut results, substitute(ty, arguments));
                        }
                    }
                }
            }
        }
        union(results)
    }
}

fn has_generic_patterns(inputs: &[Type], patterns: &[Pattern]) -> bool {
    inputs
        .iter()
        .chain(patterns.iter().flatten().flatten())
        .any(|ty| has_parameter(ty, 0))
}

fn input_regions(inputs: &[Type]) -> Vec<InputRegion> {
    fn alternatives(ty: &Type, types: &mut Vec<Type>) {
        match ty {
            Type::Union(items) => items.iter().for_each(|ty| alternatives(ty, types)),
            Type::Match(ty) => alternatives(ty.upper(), types),
            _ => collect_alternatives(types, ty.clone()),
        }
    }
    let region: InputRegion = inputs
        .iter()
        .map(|ty| {
            let mut types = Vec::new();
            alternatives(ty, &mut types);
            types
        })
        .collect();
    if region.iter().all(|alternatives| !alternatives.is_empty()) {
        vec![region]
    } else {
        vec![]
    }
}

#[derive(Clone)]
pub(super) struct MatchCoverage {
    inputs: Vec<Type>,
    patterns: Vec<Pattern>,
    remaining: Vec<InputRegion>,
    deferred: bool,
}

impl MatchCoverage {
    pub(super) fn new(inputs: Vec<Type>) -> Self {
        Self {
            remaining: input_regions(&inputs),
            deferred: has_generic_patterns(&inputs, &[]),
            inputs,
            patterns: Vec::new(),
        }
    }

    pub(super) fn select(&mut self, pattern: Pattern) -> Option<Vec<Type>> {
        self.deferred |= pattern.iter().flatten().any(|ty| has_parameter(ty, 0));
        let matched = match_regions(&mut self.remaining, &pattern);
        self.patterns.push(pattern);
        Some(
            matched?
                .into_iter()
                .enumerate()
                .map(|(index, alternatives)| {
                    let upper = union(alternatives);
                    if self.deferred && may_narrow(&upper) {
                        Type::Match(Box::new(MatchType {
                            inputs: self.inputs.clone(),
                            patterns: self.patterns.clone(),
                            projection: Projection::Parameter(index),
                            upper,
                        }))
                    } else {
                        upper
                    }
                })
                .collect(),
        )
    }

    pub(super) fn exhaustive(&self) -> bool {
        self.remaining.is_empty()
    }

    pub(super) fn deferred(&self) -> bool {
        self.deferred
    }

    pub(super) fn result(self, branch_results: Vec<Option<Type>>) -> Type {
        let mut alternatives = Vec::new();
        for ty in branch_results.iter().flatten() {
            collect_alternatives(&mut alternatives, ty.clone());
        }
        let upper = union(alternatives);
        if self.deferred {
            Type::Match(Box::new(MatchType {
                inputs: self.inputs,
                patterns: self.patterns,
                projection: Projection::Result(branch_results),
                upper,
            }))
        } else {
            upper
        }
    }
}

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
        let inputs: Vec<_> = arguments.iter().map(|arg| arg.ty.clone()).collect();
        let mut coverage = MatchCoverage::new(inputs);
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
                        .map(|ty| self.resolve_annotation(ty))
                        .transpose()
                })
                .collect::<Result<Vec<_>, _>>()?;
            branch_results.push(None);
            let Some(matched) = coverage.select(constraints) else {
                unreachable_branches.push(branch_cursor);
                continue;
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
                |checker| {
                    checker.infer_expression_with_constraints(&branch.body, expected, branch_cursor)
                },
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
            *branch_results.last_mut().unwrap() = Some(body.ty.clone());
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
                    .map(|alternatives| self.describe(&union(alternatives.clone())))
                    .collect(),
                cursor,
            });
        }
        let ty = coverage.result(branch_results);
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

fn union(mut alternatives: Vec<Type>) -> Type {
    if alternatives.len() == 1 {
        alternatives.pop().expect("one alternative")
    } else {
        Type::Union(alternatives)
    }
}

fn may_narrow(ty: &Type) -> bool {
    matches!(
        ty,
        Type::Named {
            target: TypeTarget::Parameter(_),
            ..
        } | Type::Union(_)
            | Type::Match(_)
    )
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
            Some(constraint) => {
                let (mut inside, rest): (Vec<_>, Vec<_>) = alternatives
                    .iter()
                    .cloned()
                    .partition(|ty| is_assignable(ty, constraint));
                let generic_constraint = has_parameter(constraint, 0);
                for ty in &rest {
                    if generic_constraint || has_parameter(ty, 0) {
                        // A possible match still leaves inputs for later branches.
                        collect_possible_matches(ty, constraint, &mut inside);
                    }
                }
                (inside, rest)
            }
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

fn collect_possible_matches(actual: &Type, constraint: &Type, matches: &mut Vec<Type>) {
    match constraint {
        Type::Union(alternatives) => {
            for alternative in alternatives {
                collect_possible_matches(actual, alternative, matches);
            }
        }
        _ if may_be_equal(actual, constraint) => {
            collect_alternatives(matches, constraint.clone());
        }
        _ => {}
    }
}

fn may_be_equal(left: &Type, right: &Type) -> bool {
    if same_type(left, right) {
        return true;
    }
    let parameters_may_equal = |left: &[Type], right: &[Type]| {
        left.len() == right.len()
            && left
                .iter()
                .zip(right)
                .all(|(left, right)| may_be_equal(left, right))
    };
    match (left, right) {
        (
            Type::Named {
                target: TypeTarget::Parameter(_),
                ..
            },
            _,
        )
        | (
            _,
            Type::Named {
                target: TypeTarget::Parameter(_),
                ..
            },
        ) => true,
        (
            Type::Named {
                target: left,
                arguments: left_args,
            },
            Type::Named {
                target: right,
                arguments: right_args,
            },
        ) => left == right && parameters_may_equal(left_args, right_args),
        (Type::Array(left), Type::Array(right)) => may_be_equal(left, right),
        (
            Type::Function {
                parameters: left,
                result: left_result,
            },
            Type::Function {
                parameters: right,
                result: right_result,
            },
        ) => parameters_may_equal(left, right) && may_be_equal(left_result, right_result),
        // A union nested inside an invariant type can change when its parameters are substituted.
        (Type::Union(_), _) | (_, Type::Union(_)) => {
            has_parameter(left, 0) || has_parameter(right, 0)
        }
        (Type::Match(_), _) | (_, Type::Match(_)) => true,
        _ => false,
    }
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
    fn a_generic_input_can_reach_a_concrete_branch() {
        let module = parse_from_str(
            "type A: {} type B: {}
             a: A b: B
             pick<T> = [x: T] ?(x)[[v: A] v, [v] b]
             result = pick(a)",
        )
        .unwrap();
        let checked = check_bindings(&module).unwrap();
        assert!(checked.warnings.is_empty());
        assert_eq!(checked.bindings[3].ty(), &named(0));
        let CheckedBindingBody::Definition(TypedExpr {
            kind: ExprKind::Lambda { body, .. },
            ..
        }) = &checked.bindings[2].body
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
        assert_eq!(branches.len(), 2);
        let Type::Function { parameters, result } = &branches[1].ty else {
            panic!("expected the fallback lambda");
        };
        let Type::Match(residual) = &parameters[0] else {
            panic!("expected a deferred residual");
        };
        assert_eq!(residual.upper(), &parameter);
        assert_eq!(**result, named(1));
    }

    #[test]
    fn generic_arguments_can_overlap_but_different_named_types_cannot() {
        let module = parse_from_str(
            "type A: {} type Box<T>: {} type Other<T>: {}
             a: A
             pick<T> = [x: Box<T>] ?(x)[[outside: Other<T>] a, [v: Box<A>] v, [v] a]
             result = pick<A>",
        )
        .unwrap();
        let checked = check_bindings(&module).unwrap();
        let boxed = Type::Named {
            target: TypeTarget::Declaration(TypeId(1)),
            arguments: vec![named(0)],
        };
        assert_eq!(checked.warnings.len(), 1);
        assert_eq!(
            checked.bindings[2].ty(),
            &Type::Function {
                parameters: vec![boxed.clone()],
                result: Box::new(boxed),
            }
        );
    }

    #[test]
    fn a_generic_match_returns_the_residual_at_each_instantiation() {
        let module = parse_from_str(
            "type A: {} type B: {} type Z: {} type Box<T>: {}
             a: A b: B mixed: A | B z: Z
             wrap<T>: [T] Box<T>
             mapA<T> = [x: T] ?(x)[[v: A] z, [rest] rest]
             first = mapA(a)
             second = mapA(b)
             both = mapA(mixed)
             mapped = mapA<A>
             lift<T> = [x: T] wrap(mapA(x))
             nested = lift(mixed)",
        )
        .unwrap();
        let checked = check_bindings(&module).unwrap();
        let combined = Type::Union(vec![named(2), named(1)]);
        assert!(checked.warnings.is_empty());
        assert_eq!(checked.bindings[6].ty(), &named(2));
        assert_eq!(checked.bindings[7].ty(), &named(1));
        assert_eq!(checked.bindings[8].ty(), &combined);
        assert_eq!(
            checked.bindings[9].ty(),
            &Type::Function {
                parameters: vec![named(0)],
                result: Box::new(named(2))
            },
        );
        assert_eq!(
            checked.bindings[11].ty(),
            &Type::Named {
                target: TypeTarget::Declaration(TypeId(3)),
                arguments: vec![combined]
            },
        );
    }

    #[test]
    fn a_generic_match_projects_its_residual_across_multiple_inputs() {
        let module = parse_from_str(
            "type A: {} type B: {} type C: {} type Z: {}
             input: A | C b: B c: C z: Z
             map<T, U> = [x: T, y: U] ?(x, y)[[v: A, w: B] z, [rest, other] rest]
             matched = map(input, b)
             missed = map(input, c)",
        )
        .unwrap();
        let checked = check_bindings(&module).unwrap();
        assert_eq!(
            checked.bindings[5].ty(),
            &Type::Union(vec![named(3), named(2)]),
        );
        assert_eq!(checked.bindings[6].ty(), checked.bindings[0].ty());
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
    fn a_possible_match_does_not_make_a_generic_input_exhaustive() {
        let module = parse_from_str("type A: {} pick<T> = [x: T] ?(x)[[v: A] v]").unwrap();
        assert!(matches!(
            check_bindings(&module),
            Err(CheckError::UncoveredMatchInputs { inputs, .. }) if inputs == ["type parameter 1"]
        ));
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
