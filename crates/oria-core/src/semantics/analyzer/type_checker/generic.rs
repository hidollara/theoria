use super::super::name_resolver::ValueTarget;
use super::constraints::union_remainder;
use super::expression::expression_cursor;
use super::{
    CallArgument, CallArguments, CallSite, CheckError, ExprKind, TypeChecker, TypedExpr,
    collect_alternatives, inference::intersect, is_assignable, same_type, union_type,
};
use crate::{
    Cursor,
    semantics::{Type, TypeTarget, ValueId},
    syntax,
};
use std::ptr;

#[derive(Default)]
struct Candidates {
    inputs: Vec<(Type, Option<Cursor>)>,
    provisional: Vec<Type>,
    result: Vec<Type>,
}

#[derive(Clone, Copy)]
enum Coverage {
    Required,
    UpperBound,
}

struct PartialSubstitutions<'a> {
    fixed: usize,
    inferred: &'a [Option<Type>],
    arguments: Vec<Type>,
}

impl<'a> PartialSubstitutions<'a> {
    fn new(fixed: &[Type], inferred: &'a [Option<Type>]) -> Self {
        let arguments = fixed
            .iter()
            .cloned()
            .chain(inferred.iter().enumerate().map(|(index, ty)| {
                ty.clone().unwrap_or(Type::Named {
                    target: TypeTarget::Parameter(fixed.len() + index),
                    arguments: vec![],
                })
            }))
            .collect();
        Self {
            fixed: fixed.len(),
            inferred,
            arguments,
        }
    }

    fn is_unresolved(&self, index: usize) -> bool {
        index >= self.fixed && self.inferred[index - self.fixed].is_none()
    }

    fn resolve(&self, ty: &Type) -> Option<Type> {
        (!ty.references_parameter(&|index| self.is_unresolved(index)))
            .then(|| substitute(ty, &self.arguments))
    }
}

pub(super) struct CallTypeParameters<'a> {
    pub(super) fixed: &'a [Type],
    pub(super) inferred: &'a [syntax::TypeParameter],
}

pub(super) struct InstantiatedCall {
    pub(super) callee: Box<TypedExpr>,
    pub(super) type_arguments: Vec<Type>,
    pub(super) arguments: Vec<TypedExpr>,
    pub(super) result: Type,
}

impl InstantiatedCall {
    pub(super) fn into_expr(self) -> TypedExpr {
        TypedExpr {
            ty: self.result,
            kind: ExprKind::Call {
                callee: self.callee,
                type_arguments: self.type_arguments,
                arguments: self.arguments,
            },
        }
    }
}

fn enclosing_arguments(count: usize) -> Vec<Type> {
    (0..count)
        .map(|index| Type::Named {
            target: TypeTarget::Parameter(index),
            arguments: vec![],
        })
        .collect()
}

impl<'a> TypeChecker<'a, '_> {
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
            reference.into(),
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
        let (target, parameters, enclosing) = match self
            .value_targets
            .get(&reference.name)
            .expect("the value name was resolved")
        {
            ValueTarget::Binding(id)
                if self
                    .value_targets
                    .aliases
                    .contains_key(&ptr::from_ref(&reference.name))
                    || self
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
            ValueTarget::Contract(contract) => {
                return self.contract_reference(contract, reference, expected, cursor);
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
        let ty = substitute(&target.ty, &substitutions);
        let target = self.with_contracts(target, &substitutions, cursor)?;
        Ok(TypedExpr {
            ty,
            kind: ExprKind::Specialized {
                target: Box::new(target),
                type_arguments,
            },
        })
    }

    pub(super) fn generic_reference(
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
                ty: self.reference_binding(id, cursor)?,
                kind: ExprKind::Reference(id),
            },
            type_parameters,
            enclosing,
        ))
    }

    pub(super) fn specialize_type_arguments(
        &mut self,
        reference: &syntax::NameReference,
        parameters: CallTypeParameters<'_>,
        actual: &Type,
        expected: Option<&Type>,
        cursor: Option<Cursor>,
    ) -> Result<Vec<Type>, CheckError> {
        let count = parameters.inferred.len();
        let mut resolved = self.application_arguments(reference.into(), count, cursor)?;
        let Some(unresolved) =
            first_unresolved_type_argument(&resolved, parameters.inferred, cursor)
        else {
            return Ok(resolved.into_iter().flatten().collect());
        };
        let mut candidates: Vec<_> = (0..count).map(|_| Candidates::default()).collect();
        if let Some(expected) = expected {
            let mut matches = Vec::new();
            collect_candidates(actual, expected, parameters.fixed.len(), &mut matches);
            for (index, ty) in matches {
                candidates[index].result.push(ty.clone());
            }
        }
        loop {
            let remaining = self.select_type_arguments(
                &mut resolved,
                &candidates,
                parameters.inferred,
                false,
                cursor,
            );
            let Some(error) = remaining else {
                return Err(unresolved);
            };
            if !add_residual_candidates(
                expected.map(|expected| (actual, expected, Coverage::UpperBound)),
                &PartialSubstitutions::new(parameters.fixed, &resolved),
                &mut candidates,
                cursor,
            ) {
                return Err(error);
            }
        }
    }

    pub(super) fn application_arguments(
        &self,
        site: CallSite<'_>,
        count: usize,
        cursor: Option<Cursor>,
    ) -> Result<Vec<Option<Type>>, CheckError> {
        let key = ptr::from_ref(site.name);
        let alias = self.value_targets.aliases.get(&key);
        let arity = alias.map_or(count, |alias| alias.parameters.len());
        let solved = self
            .binding_solution
            .as_ref()
            .and_then(|solution| solution.applications.get(&key))
            .or_else(|| self.diagnostic_applications.get(&key));
        let inputs = if let Some(solved) = solved {
            solved.iter().cloned().map(Some).collect()
        } else {
            self.type_scope()
                .explicit_type_arguments(site.name, site.type_arguments, arity, cursor)?
                .unwrap_or_else(|| vec![None; arity])
        };
        let Some(alias) = alias else {
            return Ok(inputs);
        };
        alias.check_target_arity(site.name, count)?;
        if let Some(error) = first_unresolved_type_argument(&inputs, alias.parameters, cursor) {
            return Err(error);
        }
        let inputs = inputs.into_iter().flatten().collect::<Vec<_>>();
        let expanded = alias.expand(site.name, &inputs)?;
        self.type_scope().record_alias_use(alias, inputs, cursor);
        Ok(expanded.into_iter().map(Some).collect())
    }

    pub(super) fn infer_instantiated_call(
        &mut self,
        callee: TypedExpr,
        type_parameters: CallTypeParameters<'_>,
        site: CallSite<'_>,
        arguments: &'a [syntax::Expr],
        expected: Option<&Type>,
        cursor: Option<Cursor>,
    ) -> Result<TypedExpr, CheckError> {
        self.instantiate_call(
            callee,
            type_parameters,
            site,
            CallArguments::positional(arguments),
            expected,
            cursor,
        )
        .map(InstantiatedCall::into_expr)
    }

    pub(super) fn instantiate_call(
        &mut self,
        callee: TypedExpr,
        type_parameters: CallTypeParameters<'_>,
        site: CallSite<'_>,
        arguments: CallArguments<impl Iterator<Item = (usize, CallArgument<'a>)> + Clone>,
        expected: Option<&Type>,
        cursor: Option<Cursor>,
    ) -> Result<InstantiatedCall, CheckError> {
        let Type::Function { parameters, result } = &callee.ty else {
            return Err(CheckError::NotCallable {
                actual: self.describe(&callee.ty),
                cursor,
            });
        };
        if parameters.len() != arguments.arity {
            return Err(CheckError::ArgumentCount {
                expected: parameters.len(),
                actual: arguments.arity,
                cursor,
            });
        }

        let fixed = type_parameters.fixed.len();
        let explicit = self.application_arguments(site, type_parameters.inferred.len(), cursor)?;
        if let Some(unresolved) =
            first_unresolved_type_argument(&explicit, type_parameters.inferred, cursor)
        {
            let mut candidates: Vec<_> = type_parameters
                .inferred
                .iter()
                .map(|_| Candidates::default())
                .collect();
            let mut actual_arguments = Vec::new();
            for (index, argument) in arguments.supplied.clone() {
                let pattern = &parameters[index];
                if !has_parameter(pattern, fixed) {
                    continue;
                }
                match self.check_call_argument(argument, None, cursor) {
                    Ok(expr) => {
                        let mut matches = Vec::new();
                        collect_candidates(pattern, &expr.ty, fixed, &mut matches);
                        if self.depends_on_parameter_requirements(&expr) {
                            for (index, ty) in matches {
                                candidates[index].provisional.push(ty.clone());
                            }
                        } else {
                            let cursor = match argument {
                                CallArgument::Expr(expr) => expression_cursor(expr),
                                CallArgument::Array(items) => {
                                    items.first().and_then(expression_cursor)
                                }
                            }
                            .or(cursor);
                            for (index, ty) in matches {
                                candidates[index].inputs.push((ty.clone(), cursor));
                            }
                            actual_arguments.push((index, expr));
                        }
                    }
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
            let mut resolved = explicit;
            loop {
                let remaining = self.select_type_arguments(
                    &mut resolved,
                    &candidates,
                    type_parameters.inferred,
                    result_is_parameter,
                    cursor,
                );
                let Some(error) = remaining else {
                    return Err(unresolved);
                };
                if !add_residual_candidates(
                    actual_arguments
                        .iter()
                        .map(|(index, actual)| {
                            (&parameters[*index], &actual.ty, Coverage::Required)
                        })
                        .chain(
                            expected
                                .map(|expected| (result.as_ref(), expected, Coverage::UpperBound)),
                        ),
                    &PartialSubstitutions::new(type_parameters.fixed, &resolved),
                    &mut candidates,
                    cursor,
                ) {
                    return Err(error);
                }
            }
        }
        let arguments_for_parameters: Vec<_> = explicit.into_iter().flatten().collect();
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
        let checked_arguments =
            self.check_each(arguments.supplied, |checker, (index, argument)| {
                checker.check_call_argument(argument, Some(&parameters[index]), cursor)
            })?;
        let result = substitute(result, &substitutions);
        let callee = self.with_contracts(callee, &substitutions, cursor)?;
        let callee = Box::new(TypedExpr {
            ty: Type::Function {
                parameters,
                result: Box::new(result.clone()),
            },
            kind: callee.kind,
        });
        Ok(InstantiatedCall {
            callee,
            type_arguments: arguments_for_parameters,
            arguments: checked_arguments,
            result,
        })
    }

    fn select_type_arguments(
        &self,
        resolved: &mut [Option<Type>],
        candidates: &[Candidates],
        parameters: &[syntax::TypeParameter],
        result_is_parameter: bool,
        cursor: Option<Cursor>,
    ) -> Option<CheckError> {
        let mut unresolved = None;
        for ((argument, candidates), parameter) in
            resolved.iter_mut().zip(candidates).zip(parameters)
        {
            if argument.is_some() {
                continue;
            }
            match self.select_type_argument(candidates, parameter, result_is_parameter, cursor) {
                Ok(ty) => {
                    *argument = Some(ty);
                }
                Err(error) => {
                    unresolved.get_or_insert(error);
                }
            }
        }
        unresolved
    }

    fn select_type_argument(
        &self,
        candidates: &Candidates,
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

        let mut provisional = candidates.provisional.iter().cloned();
        if let Some(mut bound) = provisional.next() {
            let provisional = provisional.chain(result.cloned());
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

fn first_unresolved_type_argument(
    arguments: &[Option<Type>],
    parameters: &[syntax::TypeParameter],
    cursor: Option<Cursor>,
) -> Option<CheckError> {
    let (_, parameter) = arguments
        .iter()
        .zip(parameters)
        .find(|(ty, _)| ty.is_none())?;
    Some(CheckError::CannotInferTypeArgument {
        parameter: parameter.name.as_str().into(),
        cursor,
    })
}

fn add_residual_candidates<'a>(
    matches: impl IntoIterator<Item = (&'a Type, &'a Type, Coverage)>,
    substitutions: &PartialSubstitutions<'_>,
    candidates: &mut [Candidates],
    cursor: Option<Cursor>,
) -> bool {
    let mut residuals = vec![None::<Vec<Type>>; candidates.len()];
    for (pattern, known, coverage) in matches {
        // An expected result is an upper bound, except inside invariant type arguments.
        match_type_parts(
            pattern,
            known,
            coverage,
            &mut |pattern, actual, coverage| {
                if matches!(coverage, Coverage::UpperBound) {
                    return;
                }
                let Type::Union(arms) = pattern else { return };
                let mut fixed = Vec::new();
                let mut open = Vec::new();
                let mut alternatives = Vec::new();
                for arm in arms {
                    collect_alternatives(&mut alternatives, arm.clone());
                }
                for arm in &alternatives {
                    if let Some(ty) = substitutions.resolve(arm) {
                        fixed.push(ty);
                    } else if let Type::Named {
                        target: TypeTarget::Parameter(index),
                        ..
                    } = arm
                    {
                        open.push(index - substitutions.fixed);
                    } else {
                        return;
                    }
                }
                if open.is_empty() {
                    return;
                }
                let Some(alternatives) = union_remainder(actual, fixed) else {
                    return;
                };
                for index in open {
                    let residual = residuals[index].get_or_insert_with(Vec::new);
                    for ty in &alternatives {
                        collect_alternatives(residual, ty.clone());
                    }
                }
            },
        );
    }
    let mut changed = false;
    for (residual, candidates) in residuals.into_iter().zip(candidates) {
        if let Some(residual) = residual {
            let ty = union_type(residual);
            if !candidates
                .inputs
                .iter()
                .any(|(input, _)| same_type(input, &ty))
            {
                candidates.inputs.push((ty, cursor));
                changed = true;
            }
        }
    }
    changed
}

fn collect_candidates<'a>(
    pattern: &Type,
    known: &'a Type,
    first: usize,
    candidates: &mut Vec<(usize, &'a Type)>,
) {
    match_type_parts(
        pattern,
        known,
        Coverage::UpperBound,
        &mut |pattern, known, _| {
            if let Type::Named {
                target: TypeTarget::Parameter(index),
                ..
            } = pattern
                && *index >= first
            {
                candidates.push((*index - first, known));
            }
        },
    );
}

fn match_type_parts<'a>(
    pattern: &Type,
    known: &'a Type,
    coverage: Coverage,
    visit: &mut impl FnMut(&Type, &'a Type, Coverage),
) {
    match (pattern, known) {
        (Type::Array(left), Type::Array(right)) => {
            match_type_parts(left, right, Coverage::Required, visit)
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
        ) if left == right
            && !matches!(left, TypeTarget::Parameter(_))
            && left_arguments.len() == right_arguments.len() =>
        {
            for (pattern, known) in left_arguments.iter().zip(right_arguments) {
                match_type_parts(pattern, known, Coverage::Required, visit);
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
                match_type_parts(pattern, known, Coverage::Required, visit);
            }
            match_type_parts(left_result, right_result, Coverage::Required, visit);
        }
        _ => visit(pattern, known, coverage),
    }
}

pub(super) fn has_parameter(ty: &Type, first: usize) -> bool {
    ty.references_parameter(&|index| index >= first)
}

pub(in crate::semantics::analyzer) fn substitute(ty: &Type, arguments: &[Type]) -> Type {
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
        Type::Union(items) => {
            let mut alternatives = Vec::new();
            for item in items {
                collect_alternatives(&mut alternatives, substitute(item, arguments));
            }
            union_type(alternatives)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::check_bindings;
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
        let checked = check_bindings(&module).unwrap();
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
        let checked = check_bindings(&module).unwrap();
        assert_eq!(checked.bindings[3].ty(), checked.bindings[0].ty());
    }

    use super::super::tests::binding_types;
    use super::*;
    use crate::{
        parse_from_str,
        semantics::{BindingType, TypeId},
    };

    #[test]
    fn function_arguments_specialize_generic_values_at_each_use() {
        let module = parse_from_str(
            "type A: {} type B: {} a: A b: B id<T> = [x: T] x
             use: [[A] A] A apply<T>: [[T] T, T] T
             first = use(id) second = apply(id, b)",
        )
        .unwrap();
        let library = check_bindings(&module).unwrap();
        for (id, input) in [(5, 0), (6, 1)] {
            let crate::semantics::BindingBody::Definition(call) = &library.bindings[id].body else {
                panic!("expected a definition")
            };
            let ExprKind::Call { arguments, .. } = &call.kind else {
                panic!("expected a call")
            };
            let ExprKind::Specialized { type_arguments, .. } = &arguments[0].kind else {
                panic!("expected a specialized function")
            };
            assert_eq!(
                type_arguments.as_slice(),
                std::slice::from_ref(library.bindings[input].ty())
            );
        }
    }

    #[test]
    fn a_constructor_reference_can_be_specialized_by_its_expected_type() {
        let module = parse_from_str(
            "type A: {} type Box<T> = [value: T] {}
            use: [[A] Box<A>] A result = use(Box)",
        )
        .unwrap();
        assert!(check_bindings(&module).is_ok());
    }

    #[test]
    fn a_later_use_cannot_specialize_an_unconstrained_binding() {
        let module = parse_from_str(
            "type A: {} id<T> = [x: T] x
            f = id use: [[A] A] A result = use(f)",
        )
        .unwrap();
        assert!(matches!(
            check_bindings(&module),
            Err(CheckError::CannotInferTypeArgument { .. })
        ));
    }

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
        let crate::semantics::BindingBody::Definition(value) = &checked.bindings[2].body else {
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
    fn union_remainders_exclude_concrete_and_inferred_fixed_arms() {
        let module = parse_from_str(
            "type A: {} type B: {} type Z: {}
             a: A
             ab: A | B
             toZ: [A] Z
             rest<R>: [A | R] R
             mapIf<T, Rest, Out> = [value: T | Rest, map: [T] Out]
                 ?(value)[[hit: T] map(hit), [rest] rest]
             remainder = rest(ab)
             empty = rest(a)
             mapped = mapIf(ab, toZ)
             mappedAll = mapIf(a, toZ)",
        )
        .unwrap();
        let checked = check_bindings(&module).unwrap();
        let named = |id| Type::Named {
            target: TypeTarget::Declaration(TypeId(id)),
            arguments: vec![],
        };
        assert_eq!(
            checked.bindings[5..]
                .iter()
                .map(|binding| binding.ty().clone())
                .collect::<Vec<_>>(),
            [
                named(1),
                Type::Union(vec![]),
                Type::Union(vec![named(2), named(1)]),
                named(2)
            ]
        );
    }

    #[test]
    fn all_open_union_arms_receive_the_same_residual() {
        let module = parse_from_str(
            "type A: {} type B: {}
             type Pair<T, U>: {}
             ab: A | B
             pair<T, U>: [A | T | U] Pair<T, U>
             value = pair(ab)",
        )
        .unwrap();
        let b = Type::Named {
            target: TypeTarget::Declaration(TypeId(1)),
            arguments: vec![],
        };
        assert_eq!(
            check_bindings(&module).unwrap().bindings[2].ty(),
            &Type::Named {
                target: TypeTarget::Declaration(TypeId(2)),
                arguments: vec![b.clone(), b],
            }
        );
    }

    #[test]
    fn a_function_ascription_uses_the_same_residual_as_a_call() {
        let module = parse_from_str(
            "type A: {} type B: {}
             a: A
             ab: A | B
             pick<T>: [A | T] A
             fromCall = pick(a)
             empty = pick<_>: [A] A
             remainder = pick<_>: [A | B] A",
        )
        .unwrap();
        let checked = check_bindings(&module).unwrap();
        let crate::semantics::BindingBody::Definition(call) = &checked.bindings[3].body else {
            panic!("expected a call definition");
        };
        let ExprKind::Call {
            type_arguments: inferred_from_call,
            ..
        } = &call.kind
        else {
            panic!("expected a call");
        };
        let inferred_from_ascription = |index: usize| {
            let crate::semantics::BindingBody::Definition(expr) = &checked.bindings[index].body
            else {
                panic!("expected a definition");
            };
            let ExprKind::Ascribed(expr) = &expr.kind else {
                panic!("expected an ascription");
            };
            let ExprKind::Specialized { type_arguments, .. } = &expr.kind else {
                panic!("expected a specialized reference");
            };
            type_arguments
        };
        assert_eq!(inferred_from_call, &[Type::Union(vec![])]);
        assert_eq!(inferred_from_ascription(4), inferred_from_call);
        assert_eq!(
            inferred_from_ascription(5),
            &[Type::Named {
                target: TypeTarget::Declaration(TypeId(1)),
                arguments: vec![],
            }]
        );
    }

    #[test]
    fn an_invariant_result_type_can_supply_a_union_residual() {
        let module = parse_from_str(
            "type A: {} type B: {} type Box<T>: {}
             expected: Box<A | B>
             make<T>: [] Box<A | T>
             value = make(): Box<A | B>",
        )
        .unwrap();
        let checked = check_bindings(&module).unwrap();
        assert_eq!(checked.bindings[2].ty(), checked.bindings[0].ty());
    }

    #[test]
    fn an_upper_bound_does_not_require_every_alternative_in_the_result() {
        let module = parse_from_str(
            "type A: {} type B: {}
             make<T>: [] (A | T)
             value = make(): A | B",
        )
        .unwrap();
        assert!(matches!(
            check_bindings(&module),
            Err(CheckError::CannotInferTypeArgument { parameter, .. }) if parameter.as_ref() == "T"
        ));
    }

    #[test]
    fn a_deferred_lambda_can_supply_the_input_union() {
        let module = parse_from_str(
            "type A: {} type B: {}
             ab: A | B
             use<T, Rest>: [[T] A | Rest, T] Rest
             value = use([x] ab, ab)",
        )
        .unwrap();
        assert_eq!(
            check_bindings(&module).unwrap().bindings[2].ty(),
            &Type::Named {
                target: TypeTarget::Declaration(TypeId(1)),
                arguments: vec![],
            }
        );
    }

    #[test]
    fn a_caller_type_parameter_is_not_treated_as_disjoint_from_fixed_arms() {
        let module = parse_from_str(
            "type A: {}
             rest<R>: [A | R] R
             outer<T> = [x: T] rest(x)",
        )
        .unwrap();
        assert!(matches!(
            check_bindings(&module),
            Err(CheckError::CannotInferTypeArgument { parameter, .. }) if parameter.as_ref() == "R"
        ));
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
    fn deferred_lambdas_supply_type_arguments_once_their_inputs_are_known() {
        let module = parse_from_str(
            "type Width: {}
             width: Width
             apply<I, O>: [[I] O, I] O
             chain<X, Y, Z>: [[Y] Z, [X] Y, X] Z
             inferred = apply([x] x, width)
             explicit = apply<Width, _>([x] x, width)
             chained = chain([y] y, ([x] (local) { local = x }), width)",
        )
        .unwrap();
        let checked = binding_types(&module);
        let width = |name: &str| BindingType {
            name: name.into(),
            ty: Type::Named {
                target: TypeTarget::Declaration(TypeId(0)),
                arguments: vec![],
            },
        };
        assert_eq!(
            &checked[3..],
            [width("inferred"), width("explicit"), width("chained")]
        );
    }

    #[test]
    fn grouping_a_callee_preserves_argument_driven_inference() {
        let declarations = "type A: {}
            type Box<T> = [item: T] {}
            type Receiver: { id<T>: [T] T }
            a: A
            receiver: Receiver
            id<T>: [T] T";
        for callee in ["id<_>", "Box<_>", "receiver.id<_>"] {
            let direct = parse_from_str(&format!("{declarations} value = {callee}(a)")).unwrap();
            let grouped =
                parse_from_str(&format!("{declarations} value = (({callee}))(a)")).unwrap();
            assert_eq!(
                check_bindings(&grouped).unwrap().bindings.last(),
                check_bindings(&direct).unwrap().bindings.last(),
                "{callee}",
            );
        }
    }

    #[test]
    fn a_nested_callback_result_can_depend_on_an_outer_callback_parameter() {
        let module = parse_from_str(
            "type A: {} type B: {}
             a: A
             b: B
             apply<I, J, O>: [[I] [J] O, I, J] O
             value = apply([x] [y] x, a, b)",
        )
        .unwrap();
        assert_eq!(
            check_bindings(&module).unwrap().bindings[3].ty(),
            &Type::Named {
                target: TypeTarget::Declaration(TypeId(0)),
                arguments: vec![],
            }
        );
    }

    #[test]
    fn a_cycle_between_deferred_lambdas_stays_unresolved() {
        let module = parse_from_str(
            "cycle<X, Y>: [[X] Y, [Y] X] X
             value = cycle([x] x, [y] y)",
        )
        .unwrap();
        assert!(matches!(
            check_bindings(&module),
            Err(CheckError::CannotInferTypeArgument { parameter, .. }) if parameter.as_ref() == "X"
        ));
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
            &crate::semantics::Binding {
                name: "value".into(),
                body: crate::semantics::BindingBody::Definition(TypedExpr {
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
    let result = super::check_bindings(&module).unwrap();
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
