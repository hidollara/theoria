use super::super::name_resolver::ValueTarget;
use super::constraints::BindingSolution;
use super::definitions::DefinitionResult;
use super::generic::{CallTypeParameters, InstantiatedCall};
use super::{
    BindingEntry, CallArgument, CallArguments, CallSite, CheckError, Definition, ExprKind,
    LocalBinding, State, TypeChecker, TypedExpr, collect_alternatives, is_assignable, same_type,
};
use crate::semantics::{Type, TypeTarget, ValueId};
use crate::{Cursor, syntax};
use std::ptr;

impl<'a, 's> TypeChecker<'a, 's> {
    pub(super) fn check_module_binding(&mut self, id: ValueId, result: DefinitionResult) {
        let binding = &self.bindings[id.0];
        let State::Pending(expr) = binding.state else {
            unreachable!("only pending module bindings can be checked");
        };
        let cursor = binding.name.cursor;
        let name = binding.name.as_str();
        let expected = binding.expected.clone();
        self.bindings[id.0].state = State::Inferring;
        let result = self.in_binding_scope(id, |checker| match result {
            DefinitionResult::Solved(solution) => {
                checker.materialize_solution(expr, expected.as_ref(), cursor, solution)
            }
            DefinitionResult::Unresolved(applications) => {
                let previous =
                    std::mem::replace(&mut checker.diagnostic_applications, applications);
                let result = checker.check_expr(expr, expected.as_ref(), cursor);
                checker.diagnostic_applications = previous;
                result.and(Err(CheckError::CannotInferDefinition {
                    name: name.into(),
                    cursor,
                }))
            }
        });
        match result {
            Ok(expr) => self.bindings[id.0].state = State::Checked(expr),
            Err(error) => self.fail_module_binding(id, &error),
        }
    }

    fn infer_binding(&mut self, id: ValueId, cursor: Option<Cursor>) -> Result<Type, CheckError> {
        let is_module_binding = id.0 < self.bindings.len();
        if is_module_binding {
            self.record_checked_dependency(Definition::Binding(id));
        }
        if is_module_binding
            && matches!(
                self.bindings[id.0].state,
                State::Pending(_) | State::Inferring
            )
            && let Some(ty) = self.inferred_binding_type(id)
        {
            return Ok(ty.clone());
        }
        let binding = self.binding_mut(id);
        if let State::Failed(failure) = binding.state {
            return Err(self.propagate_failure(failure));
        }
        match &binding.state {
            State::Declared(ty) => Ok(ty.clone()),
            State::Checked(expr) => Ok(expr.ty.clone()),
            State::Failed(_) => {
                unreachable!("failed bindings propagate their error before checking")
            }
            State::Inferring => Err(CheckError::CannotInferCycle {
                name: binding.name.as_str().into(),
                cursor,
            }),
            State::Pending(expr) => {
                let expr = *expr;

                let type_parameters = binding
                    .enclosing_type_parameters
                    .iter()
                    .copied()
                    .chain(binding.parameters)
                    .collect();
                let definition_cursor = binding.name.cursor;
                let definition_name = binding.name.as_str();
                let expected = binding.expected.clone();
                binding.state = State::Inferring;

                let previous_parameters =
                    std::mem::replace(&mut self.type_parameters, type_parameters);
                let previous_requirements =
                    is_module_binding.then(|| std::mem::take(&mut self.parameter_requirements));
                let previous_definition = self.checking_definition;
                if is_module_binding {
                    self.checking_definition = Some(Definition::Binding(id));
                }

                let previous_failure = self.propagated_failure.take();
                let result = match self.local_solutions.get(&id).cloned() {
                    Some(solution) => self.materialize_solution(
                        expr,
                        expected.as_ref(),
                        definition_cursor,
                        solution,
                    ),
                    None if is_module_binding => self
                        .check_expr(expr, expected.as_ref(), definition_cursor)
                        .and(Err(CheckError::CannotInferDefinition {
                            name: definition_name.into(),
                            cursor: definition_cursor,
                        })),
                    None => self.check_expr(expr, expected.as_ref(), definition_cursor),
                };
                self.checking_definition = previous_definition;

                self.type_parameters = previous_parameters;
                if let Some(requirements) = previous_requirements {
                    self.parameter_requirements = requirements;
                }
                match result {
                    Ok(checked) => {
                        self.propagated_failure = previous_failure;
                        let ty = checked.ty.clone();
                        self.binding_mut(id).state = State::Checked(checked);
                        Ok(ty)
                    }
                    Err(error) => {
                        if is_module_binding {
                            self.fail_module_binding(id, &error);
                        } else {
                            self.binding_mut(id).state = State::Pending(expr);
                        }
                        Err(error)
                    }
                }
            }
        }
    }

    pub(super) fn reference_binding(
        &mut self,
        id: ValueId,
        cursor: Option<Cursor>,
    ) -> Result<Type, CheckError> {
        if let Some(solution) = self.local_solutions.get(&id) {
            return Ok(solution.ty.clone());
        }
        self.infer_binding(id, cursor)
    }

    fn materialize_solution(
        &mut self,
        expr: &'a syntax::Expr,
        expected: Option<&Type>,
        cursor: Option<Cursor>,
        solution: BindingSolution,
    ) -> Result<TypedExpr, CheckError> {
        let ty = solution.ty.clone();
        let previous = self.binding_solution.replace(solution);
        let result = self.check_expr(expr, expected.or(Some(&ty)), cursor);
        self.binding_solution = previous;
        result
    }

    pub(super) fn check_expr(
        &mut self,
        expr: &'a syntax::Expr,
        expected: Option<&Type>,
        fallback: Option<Cursor>,
    ) -> Result<TypedExpr, CheckError> {
        let narrowed = self
            .binding_solution
            .as_ref()
            .and_then(|solution| solution.expected.get(&ptr::from_ref(expr)))
            .cloned();
        let expected = narrowed.as_ref().or(expected);
        let cursor = expression_cursor(expr).or(fallback);
        let actual = match expr {
            syntax::Expr::Member { base, name } if self.value_targets.get(&name.name).is_none() => {
                self.infer_member(base, name, expected, cursor)?
            }
            syntax::Expr::Name(name) | syntax::Expr::Member { name, .. } => {
                let target = self
                    .value_targets
                    .get(&name.name)
                    .expect("the value name was resolved");
                let generic = match target {
                    ValueTarget::Binding(id) => self
                        .binding(id)
                        .is_some_and(|binding| !binding.parameters.is_empty()),
                    ValueTarget::Constructor(_, parameters) => !parameters.is_empty(),
                    ValueTarget::Contract(_) => false,
                };
                if generic
                    || name.type_arguments.is_some()
                    || self
                        .value_targets
                        .aliases
                        .contains_key(&ptr::from_ref(&name.name))
                {
                    let actual = self.infer_specialized_reference(name, expected, cursor)?;
                    self.check_expected(&actual.ty, expected, cursor)?;
                    return Ok(actual);
                }
                let id = match target {
                    ValueTarget::Binding(id) => id,
                    ValueTarget::Contract(contract) => {
                        return self.contract_reference(contract, name, expected, cursor);
                    }
                    ValueTarget::Constructor(id, parameters) => {
                        let constructor = self.constructor(id, parameters, cursor)?;
                        self.check_expected(&constructor.ty, expected, cursor)?;
                        return Ok(constructor);
                    }
                };
                let ty = match self.local_types.get(&id) {
                    Some(ty) => ty.clone(),
                    None => {
                        if let Some(requirements) = self.parameter_requirements.get_mut(&id) {
                            requirements.use_type(expected, &name.name, cursor)?
                        } else {
                            self.reference_binding(id, cursor)?
                        }
                    }
                };
                TypedExpr {
                    ty,
                    kind: ExprKind::Reference(id),
                }
            }
            syntax::Expr::Body(body) => {
                return self.infer_body(body, expected, cursor);
            }
            syntax::Expr::Ascribed { expr, ty } => {
                let ty = self.type_scope().resolve_annotation(ty)?;
                let expr = self.check_expr(expr, Some(&ty), cursor)?;
                TypedExpr {
                    ty,
                    kind: ExprKind::Ascribed(Box::new(expr)),
                }
            }
            syntax::Expr::Array(items) => self.infer_array(items, expected, cursor)?,
            syntax::Expr::Lambda(lambda) => self.infer_lambda(lambda, expected, cursor)?,
            syntax::Expr::Match {
                arguments,
                branches,
            } => self.infer_match(arguments, branches, expected, cursor)?,
            syntax::Expr::Call { callee, arguments } => {
                let mut callee = callee.as_ref();
                while let syntax::Expr::Body(body) = callee
                    && body.bindings.as_ref().is_none_or(Vec::is_empty)
                {
                    callee = &body.result;
                }
                if let syntax::Expr::Member { base, name } = callee
                    && self.value_targets.get(&name.name).is_none()
                {
                    let actual = self.infer_member_call(base, name, arguments, expected, cursor)?;
                    self.check_expected(&actual.ty, expected, cursor)?;
                    return Ok(actual);
                }
                if let syntax::Expr::Name(name) | syntax::Expr::Member { name, .. } = callee
                    && let Some(target) = self.value_targets.get(&name.name)
                {
                    let actual = match target {
                        ValueTarget::Contract(id) => {
                            Some(self.infer_contract_call(id, name, arguments, cursor)?)
                        }
                        ValueTarget::Binding(id)
                            if self
                                .binding(id)
                                .is_some_and(|binding| !binding.parameters.is_empty()) =>
                        {
                            Some(self.infer_generic_call(id, name, arguments, expected, cursor)?)
                        }
                        ValueTarget::Constructor(id, parameters)
                            if !parameters.is_empty() || name.type_arguments.is_some() =>
                        {
                            let constructor = self.constructor(id, parameters, cursor)?;
                            Some(self.infer_instantiated_call(
                                constructor,
                                CallTypeParameters {
                                    fixed: &[],
                                    inferred: parameters,
                                },
                                name.into(),
                                arguments,
                                expected,
                                cursor,
                            )?)
                        }
                        _ => None,
                    };
                    if let Some(actual) = actual {
                        self.check_expected(&actual.ty, expected, cursor)?;
                        return Ok(actual);
                    }
                }
                let callee = self.infer_callee(callee, arguments, expected, cursor)?;
                let Type::Function { parameters, result } = &callee.ty else {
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
                let arguments = self.check_each(
                    parameters.iter().zip(arguments),
                    |checker, (expected, argument)| {
                        checker.check_expr(argument, Some(expected), cursor)
                    },
                )?;
                TypedExpr {
                    ty: result.as_ref().clone(),
                    kind: ExprKind::Call {
                        callee: Box::new(callee),
                        type_arguments: vec![],
                        arguments,
                    },
                }
            }
            syntax::Expr::Tag(tag) => self.infer_tag(tag, expected, cursor)?,
            syntax::Expr::Literal(text) => {
                let ty = expected.ok_or(CheckError::CannotInferLiteralType { cursor })?;
                if !matches!(
                    ty,
                    Type::Named { target: TypeTarget::Declaration(id), .. }
                        if self.declarations[id.0].has_literal_parser
                ) {
                    return Err(CheckError::LiteralParserRequired {
                        ty: self.describe(ty),
                        cursor,
                    });
                }
                TypedExpr {
                    ty: ty.clone(),
                    kind: ExprKind::ParseLiteral {
                        text: text.clone(),
                        scope: self.value_targets.literal_scopes[&ptr::from_ref(expr)].clone(),
                    },
                }
            }
        };
        self.check_expected(&actual.ty, expected, cursor)?;
        Ok(actual)
    }

    fn infer_tag(
        &mut self,
        tag: &syntax::Tag,
        expected: Option<&Type>,
        cursor: Option<Cursor>,
    ) -> Result<TypedExpr, CheckError> {
        let tag = self.value_targets.tag(tag).expect("the tag was resolved");
        let site = CallSite {
            name: tag.name,
            type_arguments: None,
        };
        let parameters = tag.parameters.clone();
        let arity = parameters.len();
        let supplied = tag.arguments.clone();
        let (target, type_parameters) = match tag.target {
            ValueTarget::Constructor(owner, parameters) => {
                (self.constructor(owner, parameters, cursor)?, parameters)
            }
            ValueTarget::Binding(id) => {
                let (callee, parameters, _) = self.generic_reference(id, cursor)?;
                (callee, parameters)
            }
            ValueTarget::Contract(_) => unreachable!("tags resolve to constructors or functions"),
        };
        let call = self.instantiate_call(
            target,
            CallTypeParameters {
                fixed: &[],
                inferred: type_parameters,
            },
            site,
            CallArguments {
                arity,
                supplied: supplied.iter().copied(),
            },
            expected,
            cursor,
        )?;
        if supplied.len() == arity {
            return Ok(call.into_expr());
        }
        let InstantiatedCall {
            callee,
            type_arguments,
            arguments,
            result,
        } = call;
        let Type::Function {
            parameters: parameter_types,
            ..
        } = &callee.ty
        else {
            unreachable!("a checked tag has a function type");
        };
        let mut values: Vec<_> = (0..arity).map(|_| None).collect();
        for ((index, _), argument) in supplied.into_iter().zip(arguments) {
            values[index] = Some(argument);
        }
        // Defaults may reference any argument binding, including a later one.
        let locals: Vec<_> = values
            .iter()
            .zip(parameter_types)
            .map(|(value, parameter_type)| {
                let id = ValueId(self.next_value_id);
                self.next_value_id += 1;
                (
                    id,
                    value
                        .as_ref()
                        .map_or_else(|| parameter_type.clone(), |expr| expr.ty.clone()),
                )
            })
            .collect();
        let mut bindings = Vec::with_capacity(arity);
        for (index, (parameter, value)) in parameters.iter().zip(values).enumerate() {
            let expr = if let Some(value) = value {
                value
            } else {
                let parameter_id =
                    self.local_id(parameter.expect("a defaulted parameter has a name"));
                let helper = self.default_functions[&parameter_id];
                let dependencies = &self
                    .value_targets
                    .parameter_default(parameter_id)
                    .expect("an omitted argument has a default")
                    .dependencies;
                let ty = parameter_types[index].clone();
                let mut default = TypedExpr {
                    ty: Type::Function {
                        parameters: dependencies
                            .iter()
                            .map(|&position| parameter_types[position].clone())
                            .collect(),
                        result: Box::new(ty.clone()),
                    },
                    kind: ExprKind::Reference(helper),
                };
                if let ExprKind::WithContracts { evidence, .. } = &callee.kind {
                    default = TypedExpr {
                        ty: default.ty.clone(),
                        kind: ExprKind::WithContracts {
                            target: Box::new(default),
                            evidence: evidence.clone(),
                        },
                    };
                }
                TypedExpr {
                    ty,
                    kind: ExprKind::Call {
                        callee: Box::new(default),
                        type_arguments: type_arguments.clone(),
                        arguments: dependencies
                            .iter()
                            .map(|&position| local_reference(&locals[position]))
                            .collect(),
                    },
                }
            };
            bindings.push(LocalBinding {
                id: locals[index].0,
                expr,
            });
        }
        let arguments = locals.iter().map(local_reference).collect();
        Ok(TypedExpr {
            ty: result.clone(),
            kind: ExprKind::Body {
                result: Box::new(
                    InstantiatedCall {
                        callee,
                        type_arguments,
                        arguments,
                        result,
                    }
                    .into_expr(),
                ),
                bindings: bindings.into(),
            },
        })
    }

    pub(super) fn check_expected(
        &self,
        actual: &Type,
        expected: Option<&Type>,
        cursor: Option<Cursor>,
    ) -> Result<(), CheckError> {
        let available =
            super::super::name_resolver::resolve_bounds(&self.type_scope(), self.contracts, 0)?;
        self.validate_type(actual, &available, cursor)?;
        if let Some(expected) = expected {
            self.validate_type(expected, &available, cursor)?;
        }
        if let Some(expected) = expected
            && !is_assignable(actual, expected)
        {
            return Err(CheckError::TypeMismatch {
                expected: self.describe(expected),
                actual: self.describe(actual),
                cursor,
            });
        }
        Ok(())
    }

    pub(super) fn check_each<T, U>(
        &mut self,
        items: impl IntoIterator<Item = T>,
        mut check: impl FnMut(&mut Self, T) -> Result<U, CheckError>,
    ) -> Result<Vec<U>, CheckError> {
        let mut checked = Vec::new();
        let mut pending = None;
        for item in items {
            match check(self, item) {
                Ok(expr) => checked.push(expr),
                Err(error)
                    if !self.parameter_requirements.is_empty() && error.needs_expected_type() =>
                {
                    pending.get_or_insert(error);
                }
                Err(error) => return Err(error),
            }
        }
        if let Some(error) = pending {
            return Err(error);
        }
        Ok(checked)
    }

    fn infer_body(
        &mut self,
        body: &'a syntax::Body,
        expected: Option<&Type>,
        cursor: Option<Cursor>,
    ) -> Result<TypedExpr, CheckError> {
        self.check_body(body, |checker, result| {
            checker.check_expr(result, expected, cursor)
        })
    }

    fn check_body(
        &mut self,
        body: &'a syntax::Body,
        check_result: impl FnOnce(&mut Self, &'a syntax::Expr) -> Result<TypedExpr, CheckError>,
    ) -> Result<TypedExpr, CheckError> {
        let Some(bindings) = body
            .bindings
            .as_deref()
            .filter(|bindings| !bindings.is_empty())
        else {
            return check_result(self, &body.result);
        };
        let (result, bindings) =
            self.with_local_bindings(bindings, |checker| check_result(checker, &body.result))?;
        Ok(TypedExpr {
            ty: result.ty.clone(),
            kind: ExprKind::Body {
                result: Box::new(result),
                bindings: bindings.into(),
            },
        })
    }

    pub(super) fn with_local_bindings<T>(
        &mut self,
        bindings: &'a [syntax::Attributed<syntax::BindingDefinition>],
        check: impl FnOnce(&mut Self) -> Result<T, CheckError>,
    ) -> Result<(T, Vec<LocalBinding>), CheckError> {
        let mut ids = Vec::with_capacity(bindings.len());
        for binding in bindings {
            let binding = &binding.item;
            let id = self.local_id(&binding.name);
            if let Some(solution) = self
                .binding_solution
                .as_ref()
                .and_then(|solution| solution.local(id))
            {
                self.local_solutions.insert(id, solution.clone());
            }
            self.local_bindings.insert(
                id,
                BindingEntry {
                    name: &binding.name,
                    parameters: binding.parameters.as_deref().unwrap_or_default(),
                    enclosing_type_parameters: self.type_parameters.clone(),

                    state: State::Pending(&binding.expr),
                    expected: None,
                },
            );
            ids.push(id);
        }

        let result = ids
            .iter()
            .try_for_each(|&id| self.record_binding_bounds(id))
            .and_then(|()| check(self));
        let result = match result {
            Err(error)
                if self.parameter_requirements.is_empty() || !error.needs_expected_type() =>
            {
                Err(error)
            }
            result => self
                .check_each(ids.iter().copied(), |checker, id| {
                    let cursor = checker
                        .binding(id)
                        .expect("a local binding has been registered")
                        .name
                        .cursor;
                    checker.infer_binding(id, cursor).map(|_| ())
                })
                .and(result),
        };

        let mut bindings = Vec::with_capacity(ids.len());
        for id in ids {
            self.local_solutions.remove(&id);
            let binding = self
                .local_bindings
                .remove(&id)
                .expect("a local binding has been registered");
            if let State::Checked(expr) = binding.state {
                bindings.push(LocalBinding { id, expr });
            }
        }
        Ok((result?, bindings))
    }

    fn infer_lambda(
        &mut self,
        lambda: &'a syntax::Lambda,
        expected: Option<&Type>,
        cursor: Option<Cursor>,
    ) -> Result<TypedExpr, CheckError> {
        let expected = unique_expected(expected, |ty| matches!(ty, Type::Function { .. }));
        let (expected_parameters, expected_result) = match expected {
            Some(Type::Function { parameters, result }) => {
                if parameters.len() != lambda.parameters.len() {
                    return Err(CheckError::ArgumentCount {
                        expected: parameters.len(),
                        actual: lambda.parameters.len(),
                        cursor,
                    });
                }
                (Some(parameters.as_slice()), Some(result.as_ref()))
            }
            _ => (None, None),
        };

        let mut parameter_types = self.type_scope().lambda_annotations(lambda)?;
        if let Some(expected_parameters) = expected_parameters {
            for ((ty, expected), parameter) in parameter_types
                .iter_mut()
                .zip(expected_parameters)
                .zip(&lambda.parameters)
            {
                if let Some(ty) = ty
                    && !same_type(ty, expected)
                {
                    return Err(CheckError::TypeMismatch {
                        expected: self.describe(expected),
                        actual: self.describe(ty),
                        cursor: parameter.item.name.cursor.or(cursor),
                    });
                }
                ty.get_or_insert_with(|| expected.clone());
            }
        }
        if let Some(inferred) = self
            .binding_solution
            .as_ref()
            .and_then(|solution| solution.lambda_parameters.get(&ptr::from_ref(lambda)))
        {
            for (ty, inferred) in parameter_types.iter_mut().zip(inferred) {
                ty.get_or_insert_with(|| inferred.clone());
            }
        }
        self.check_lambda(lambda, parameter_types, expected_result, cursor)
    }

    fn infer_callee(
        &mut self,
        callee: &'a syntax::Expr,
        arguments: &'a [syntax::Expr],
        expected_result: Option<&Type>,
        cursor: Option<Cursor>,
    ) -> Result<TypedExpr, CheckError> {
        let Some(lambda) = called_lambda(callee) else {
            return self.check_expr(callee, None, cursor);
        };
        if lambda.parameters.len() != arguments.len() {
            return Err(CheckError::ArgumentCount {
                expected: lambda.parameters.len(),
                actual: arguments.len(),
                cursor,
            });
        }
        let mut parameter_types = self.type_scope().lambda_annotations(lambda)?;
        if let Some(inferred) = self
            .binding_solution
            .as_ref()
            .and_then(|solution| solution.lambda_parameters.get(&ptr::from_ref(lambda)))
        {
            for (ty, inferred) in parameter_types.iter_mut().zip(inferred) {
                ty.get_or_insert_with(|| inferred.clone());
            }
        }
        self.check_called_lambda(callee, parameter_types, expected_result, cursor)
    }

    fn check_called_lambda(
        &mut self,
        callee: &'a syntax::Expr,
        parameter_types: Vec<Option<Type>>,
        expected_result: Option<&Type>,
        cursor: Option<Cursor>,
    ) -> Result<TypedExpr, CheckError> {
        match callee {
            syntax::Expr::Body(body) => self.check_body(body, |checker, result| {
                checker.check_called_lambda(result, parameter_types, expected_result, cursor)
            }),
            syntax::Expr::Lambda(lambda) => {
                self.check_lambda(lambda, parameter_types, expected_result, cursor)
            }
            _ => unreachable!("the call target ends in a lambda"),
        }
    }

    fn check_lambda(
        &mut self,
        lambda: &'a syntax::Lambda,
        mut parameter_types: Vec<Option<Type>>,
        expected_result: Option<&Type>,
        cursor: Option<Cursor>,
    ) -> Result<TypedExpr, CheckError> {
        let parameters: Vec<_> = lambda
            .parameters
            .iter()
            .map(|parameter| self.local_id(&parameter.item.name))
            .collect();
        let (defaults, body) = self.check_parameter_scope(
            &lambda.parameters,
            &parameters,
            &mut parameter_types,
            |checker| {
                let defaults = checker.check_parameter_defaults(&parameters)?;
                let body = checker.check_expr(&lambda.body, expected_result, cursor)?;
                Ok((defaults, body))
            },
        )?;
        let parameter_types: Vec<_> = parameter_types
            .into_iter()
            .map(|ty| ty.expect("each lambda parameter has a type"))
            .collect();
        if !defaults.is_empty() {
            let arguments: Vec<_> = parameters
                .iter()
                .copied()
                .zip(parameter_types.iter().cloned())
                .collect();
            self.save_default_functions("tag function", &arguments, defaults);
        }
        let result = expected_result.unwrap_or(&body.ty).clone();
        Ok(TypedExpr {
            ty: Type::Function {
                parameters: parameter_types,
                result: Box::new(result),
            },
            kind: ExprKind::Lambda {
                parameters,
                body: Box::new(body),
            },
        })
    }

    pub(super) fn check_call_argument(
        &mut self,
        argument: CallArgument<'a>,
        expected: Option<&Type>,
        cursor: Option<Cursor>,
    ) -> Result<TypedExpr, CheckError> {
        match argument {
            CallArgument::Expr(expr) => self.check_expr(expr, expected, cursor),
            CallArgument::Array(items) => {
                let array = self.infer_array(items, expected, cursor)?;
                self.check_expected(&array.ty, expected, cursor)?;
                Ok(array)
            }
        }
    }

    fn infer_array(
        &mut self,
        items: &'a [syntax::Expr],
        expected: Option<&Type>,
        cursor: Option<Cursor>,
    ) -> Result<TypedExpr, CheckError> {
        if let Some(Type::Array(element)) =
            unique_expected(expected, |ty| matches!(ty, Type::Array(_)))
        {
            let items = self.check_each(items, |checker, item| {
                checker.check_expr(item, Some(element), cursor)
            })?;
            return Ok(TypedExpr {
                ty: Type::Array(element.clone()),
                kind: ExprKind::Array(items),
            });
        }
        if items.is_empty() {
            return Err(CheckError::CannotInferArrayElement { cursor });
        }

        let mut alternatives = Vec::new();
        let items = self.check_each(items, |checker, item| {
            checker.check_expr(item, None, cursor)
        })?;
        for item in &items {
            collect_alternatives(&mut alternatives, item.ty.clone());
        }
        let element = if alternatives.len() == 1 {
            alternatives.pop().expect("a single array element type")
        } else {
            Type::Union(alternatives)
        };
        Ok(TypedExpr {
            ty: Type::Array(Box::new(element)),
            kind: ExprKind::Array(items),
        })
    }
}

fn local_reference((id, ty): &(ValueId, Type)) -> TypedExpr {
    TypedExpr {
        ty: ty.clone(),
        kind: ExprKind::Reference(*id),
    }
}

fn called_lambda(expr: &syntax::Expr) -> Option<&syntax::Lambda> {
    match expr {
        syntax::Expr::Lambda(lambda) => Some(lambda),
        syntax::Expr::Body(body) => called_lambda(&body.result),
        _ => None,
    }
}

fn unique_expected(expected: Option<&Type>, matches: impl Fn(&Type) -> bool) -> Option<&Type> {
    fn collect<'a>(
        ty: &'a Type,
        matches: &impl Fn(&Type) -> bool,
        found: &mut Option<&'a Type>,
    ) -> bool {
        if let Type::Union(items) = ty {
            items.iter().all(|item| collect(item, matches, found))
        } else if matches(ty) {
            same_type(found.get_or_insert(ty), ty)
        } else {
            true
        }
    }
    let mut found = None;
    collect(expected?, &matches, &mut found)
        .then_some(found)
        .flatten()
}

pub(super) fn expression_cursor(expr: &syntax::Expr) -> Option<Cursor> {
    match expr {
        syntax::Expr::Name(name) | syntax::Expr::Member { name, .. } => name.name.cursor,
        syntax::Expr::Call { callee, .. } => expression_cursor(callee),
        syntax::Expr::Body(body) => expression_cursor(&body.result),
        syntax::Expr::Ascribed { expr, .. } => expression_cursor(expr),
        syntax::Expr::Tag(tag) => tag.name.as_slice().first().and_then(|name| name.cursor),
        syntax::Expr::Match { arguments, .. } => arguments.first().and_then(expression_cursor),
        syntax::Expr::Lambda(lambda) => lambda
            .parameters
            .first()
            .and_then(|parameter| parameter.item.name.cursor)
            .or_else(|| expression_cursor(&lambda.body)),
        _ => None,
    }
}
