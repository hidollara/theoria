use super::super::name_resolver::{TypeScope, resolve_bounds};
use super::constraints::implementation_arguments;
use super::generic::substitute;
use super::{TypeChecker, collect_alternatives, same_types};
use crate::semantics::{
    CheckError, ContractBound, ContractEvidence, ContractId, ExprKind, ResolveError, Type,
    TypeTarget, TypedExpr, ValueId,
};
use crate::{Cursor, syntax};

pub(super) fn contract_callee(mut expr: &syntax::Expr) -> Option<&syntax::NameReference> {
    while let syntax::Expr::Body(body) = expr
        && body.bindings.as_ref().is_none_or(Vec::is_empty)
    {
        expr = &body.result;
    }
    match expr {
        syntax::Expr::Name(name) | syntax::Expr::Member { name, .. } => Some(name),
        _ => None,
    }
}

impl<'a, 's> TypeChecker<'a, 's> {
    pub(super) fn infer_contract_call(
        &mut self,
        contract: ContractId,
        reference: &syntax::NameReference,
        arguments: &'a [syntax::Expr],
        cursor: Option<Cursor>,
    ) -> Result<TypedExpr, CheckError> {
        let [receiver] = arguments else {
            return Err(CheckError::ArgumentCount {
                expected: 1,
                actual: arguments.len(),
                cursor,
            });
        };
        let receiver = self.check_expr(receiver, None, cursor)?;
        let (result, evidence) = self.select_contract(contract, reference, &receiver.ty, cursor)?;
        Ok(TypedExpr {
            ty: result,
            kind: ExprKind::ContractCall {
                receiver: Box::new(receiver),
                evidence,
            },
        })
    }

    pub(super) fn contract_reference(
        &mut self,
        contract: ContractId,
        reference: &syntax::NameReference,
        expected: Option<&Type>,
        cursor: Option<Cursor>,
    ) -> Result<TypedExpr, CheckError> {
        let Some(Type::Function { parameters, .. }) = expected else {
            return Err(CheckError::CannotInferContractArguments {
                contract: reference.name.as_str().into(),
                cursor,
            });
        };
        let [receiver] = parameters.as_slice() else {
            return Err(CheckError::ArgumentCount {
                expected: 1,
                actual: parameters.len(),
                cursor,
            });
        };
        let (result, evidence) = self.select_contract(contract, reference, receiver, cursor)?;
        let ty = Type::Function {
            parameters: parameters.clone(),
            result: Box::new(result),
        };
        self.check_expected(&ty, expected, cursor)?;
        Ok(TypedExpr {
            ty,
            kind: ExprKind::ContractFunction(evidence),
        })
    }

    fn select_contract(
        &mut self,
        contract: ContractId,
        reference: &syntax::NameReference,
        receiver: &Type,
        cursor: Option<Cursor>,
    ) -> Result<(Type, ContractEvidence), CheckError> {
        let name = &reference.name;
        let declaration =
            self.contracts[contract.0]
                .as_ref()
                .ok_or_else(|| ResolveError::UnknownContract {
                    name: name.as_str().into(),
                    cursor,
                })?;
        let arguments = self
            .application_arguments(reference.into(), declaration.parameter_count, cursor)?
            .into_iter()
            .collect::<Option<Vec<_>>>()
            .ok_or_else(|| CheckError::CannotInferContractArguments {
                contract: name.as_str().into(),
                cursor,
            })?;
        let result = substitute(&declaration.result, &arguments);
        let bounds = resolve_bounds(&self.type_scope(), self.contracts, 0)?;
        for ty in &arguments {
            self.validate_type(ty, &bounds, cursor)?;
        }
        self.bound_evidence(&declaration.bounds, &arguments, &bounds, cursor)?;
        let evidence = self.implementation_scope().contract_evidence(
            receiver,
            contract,
            &arguments,
            &bounds,
            cursor,
            &mut Vec::new(),
        )?;
        self.check_evidence_dependencies(&evidence)?;
        Ok((result, evidence))
    }

    pub(super) fn record_binding_bounds(&mut self, id: ValueId) -> Result<(), CheckError> {
        if self.checked_bounds.contains_key(&id) {
            return Ok(());
        }
        let bounds = self.binding_bounds(id)?;
        if !bounds.is_empty() {
            let binding = self.binding(id).unwrap();
            let scope = self
                .value_scopes
                .get(id.0)
                .copied()
                .unwrap_or_else(|| self.definition_scope());
            let mut available = resolve_bounds(
                &TypeScope {
                    scope,
                    declarations: self.declarations,
                    parameters: &binding.enclosing_type_parameters,
                },
                self.contracts,
                0,
            )?;
            available.extend_from_slice(&bounds);
            self.validate_bound_arguments(&bounds, &available, binding.name.cursor)?;
            self.checked_bounds.insert(id, bounds);
        }
        Ok(())
    }

    fn binding_bounds(&self, id: ValueId) -> Result<Vec<ContractBound>, ResolveError> {
        let binding = self.binding(id).expect("a referenced binding exists");
        if binding
            .parameters
            .iter()
            .all(|parameter| parameter.bounds.is_empty())
        {
            return Ok(Vec::new());
        }
        let module = self
            .value_scopes
            .get(id.0)
            .copied()
            .unwrap_or_else(|| self.definition_scope());
        let parameters: Vec<_> = binding
            .enclosing_type_parameters
            .iter()
            .copied()
            .chain(binding.parameters)
            .collect();
        resolve_bounds(
            &TypeScope {
                scope: module,
                declarations: self.declarations,
                parameters: &parameters,
            },
            self.contracts,
            binding.enclosing_type_parameters.len(),
        )
    }

    pub(super) fn with_contracts(
        &mut self,
        mut target: TypedExpr,
        substitutions: &[Type],
        cursor: Option<Cursor>,
    ) -> Result<TypedExpr, CheckError> {
        let required = match &target.kind {
            ExprKind::Reference(id) => self.binding_bounds(*id)?,
            ExprKind::Constructor(owner) => self.declarations[owner.0].bounds.clone(),
            ExprKind::Member { member, .. } => {
                let declaration = match &self.members[member.owner.0] {
                    Some(super::MemberState::Checked(checked)) => &checked.members[member.index],
                    _ => self.type_candidates[member.owner.0].members[member.index]
                        .as_ref()
                        .unwrap(),
                };
                self.member_bounds(member.owner, &declaration.type_parameters)?
            }
            _ => return Ok(target),
        };
        let available = resolve_bounds(&self.type_scope(), self.contracts, 0)?;
        for ty in substitutions {
            self.validate_type(ty, &available, cursor)?;
        }
        if required.is_empty() {
            return Ok(target);
        }
        let evidence = self.bound_evidence(&required, substitutions, &available, cursor)?;
        for implementation in &evidence {
            self.check_evidence_dependencies(implementation)?;
        }
        target = TypedExpr {
            ty: target.ty.clone(),
            kind: ExprKind::WithContracts {
                target: Box::new(target),
                evidence,
            },
        };
        Ok(target)
    }

    fn bound_evidence(
        &self,
        required: &[ContractBound],
        substitutions: &[Type],
        available: &[ContractBound],
        cursor: Option<Cursor>,
    ) -> Result<Vec<ContractEvidence>, CheckError> {
        required
            .iter()
            .map(|bound| {
                self.implementation_scope().contract_evidence(
                    &substitutions[bound.parameter],
                    bound.contract,
                    &bound
                        .arguments
                        .iter()
                        .map(|ty| substitute(ty, substitutions))
                        .collect::<Vec<_>>(),
                    available,
                    cursor,
                    &mut Vec::new(),
                )
            })
            .collect()
    }

    fn member_bounds(
        &self,
        owner: crate::semantics::TypeId,
        member: &[syntax::TypeParameter],
    ) -> Result<Vec<ContractBound>, ResolveError> {
        let scope = self.type_scopes[owner.0];
        let enclosing = scope.type_parameters[&owner];
        let parameters = enclosing.iter().chain(member).collect::<Vec<_>>();
        resolve_bounds(
            &TypeScope {
                scope,
                declarations: self.declarations,
                parameters: &parameters,
            },
            self.contracts,
            enclosing.len(),
        )
    }

    pub(super) fn validate_type(
        &self,
        ty: &Type,
        available: &[ContractBound],
        cursor: Option<Cursor>,
    ) -> Result<(), CheckError> {
        match ty {
            Type::Named { target, arguments } => {
                for argument in arguments {
                    self.validate_type(argument, available, cursor)?;
                }
                if let TypeTarget::Declaration(id) = target {
                    self.bound_evidence(
                        &self.declarations[id.0].bounds,
                        arguments,
                        available,
                        cursor,
                    )?;
                }
            }
            Type::Array(item) => self.validate_type(item, available, cursor)?,
            Type::Union(items) => {
                for ty in items {
                    self.validate_type(ty, available, cursor)?;
                }
            }
            Type::Function { parameters, result } => {
                for ty in parameters {
                    self.validate_type(ty, available, cursor)?;
                }
                self.validate_type(result, available, cursor)?;
            }
        }
        Ok(())
    }

    pub(super) fn validate_alias_uses(&mut self) {
        let mut checked = std::collections::HashMap::new();
        loop {
            let mut changed = false;
            self.scope.visit_scopes(&mut |scope| {
                let offset = checked.entry(std::ptr::from_ref(scope)).or_insert(0);
                let uses = scope.alias_uses.borrow()[*offset..].to_vec();
                *offset += uses.len();
                changed |= !uses.is_empty();
                for usage in uses {
                    let Some(required) = self.alias_bounds.get(&usage.definition) else {
                        continue;
                    };
                    let parameters = usage.parameters.iter().collect::<Vec<_>>();
                    let result = resolve_bounds(
                        &TypeScope {
                            scope,
                            declarations: self.declarations,
                            parameters: &parameters,
                        },
                        self.contracts,
                        0,
                    )
                    .map_err(CheckError::from)
                    .and_then(|available| {
                        for input in &usage.inputs {
                            self.validate_type(input, &available, usage.cursor)?;
                        }
                        self.bound_evidence(required, &usage.inputs, &available, usage.cursor)
                            .map(|_| ())
                    });
                    if let Err(error) = result {
                        self.record_failure(&error);
                    }
                }
            });
            if !changed {
                break;
            }
        }
    }

    pub(super) fn validate_signatures(&mut self) {
        self.scope
            .visit_specializations(&mut |name, alias, scope, ty, value, contract| {
                let arguments = &alias.arguments;
                let parameters = alias.parameters.iter().collect::<Vec<_>>();
                let available = match resolve_bounds(
                    &TypeScope {
                        scope,
                        declarations: self.declarations,
                        parameters: &parameters,
                    },
                    self.contracts,
                    0,
                ) {
                    Ok(bounds) => bounds,
                    Err(error) => {
                        self.record_failure(&error.into());
                        return;
                    }
                };
                self.alias_bounds
                    .insert(std::ptr::from_ref(name), available.clone());
                let check = |count, bounds: &[ContractBound]| -> Result<(), CheckError> {
                    if arguments.len() != count {
                        return Err(ResolveError::TypeArgumentCount {
                            name: name.as_str().into(),
                            expected: count,
                            actual: arguments.len(),
                            cursor: name.cursor,
                        }
                        .into());
                    }
                    self.bound_evidence(bounds, arguments, &available, name.cursor)?;
                    Ok(())
                };
                let result = (|| {
                    self.validate_bound_arguments(&available, &available, name.cursor)?;
                    for argument in arguments {
                        self.validate_type(argument, &available, name.cursor)?;
                    }
                    if let Some(id) = ty {
                        let declaration = &self.declarations[id.0];
                        check(declaration.parameter_count, &declaration.bounds)?;
                    }
                    if let Some(super::super::name_resolver::ValueTarget::Binding(id)) = value {
                        check(
                            self.bindings[id.0].parameters.len(),
                            self.checked_bounds
                                .get(&id)
                                .map(Vec::as_slice)
                                .unwrap_or_default(),
                        )?;
                    }
                    if let Some(declaration) = contract.and_then(|id| self.contracts[id.0].as_ref())
                    {
                        check(declaration.parameter_count, &declaration.bounds)?;
                    }
                    Ok(())
                })();
                if let Err(error) = result {
                    self.record_failure(&error);
                }
            });
        for declaration in self.contracts.iter().flatten() {
            if let Err(error) = self
                .validate_bound_arguments(&declaration.bounds, &declaration.bounds, None)
                .and_then(|()| self.validate_type(&declaration.result, &declaration.bounds, None))
            {
                self.record_failure(&error);
            }
        }
        for index in 0..self.members.len() {
            let owner = crate::semantics::TypeId(index);
            if let Err(error) = self.validate_member_signatures(owner) {
                let failure = self.record_failure(&error);
                self.fail_definition(super::Definition::Type(owner), failure);
            }
        }
        for index in 0..self.bindings.len() {
            let id = ValueId(index);
            let binding = &self.bindings[index];
            let available = self
                .checked_bounds
                .get(&id)
                .map(Vec::as_slice)
                .unwrap_or_default();
            let ty = match &binding.state {
                super::State::Declared(ty) => Some(ty),
                _ => binding.expected.as_ref(),
            };
            if let Some(ty) = ty
                && let Err(error) = self.validate_type(ty, available, binding.name.cursor)
            {
                self.fail_module_binding(id, &error);
            }
        }
        for index in 0..self.implementations.len() {
            let implementation = self.implementations[index];
            let required = &self.contracts[implementation.contract.0]
                .as_ref()
                .unwrap()
                .bounds;
            let cursor = self.bindings[implementation.function.0].name.cursor;
            let result = implementation
                .arguments
                .iter()
                .try_for_each(|ty| self.validate_type(ty, &implementation.bounds, cursor))
                .and_then(|()| {
                    self.bound_evidence(
                        required,
                        &implementation.arguments,
                        &implementation.bounds,
                        cursor,
                    )
                });
            if let Err(error) = result {
                self.fail_module_binding(implementation.function, &error);
            }
        }
    }

    fn validate_bound_arguments(
        &self,
        bounds: &[ContractBound],
        available: &[ContractBound],
        cursor: Option<Cursor>,
    ) -> Result<(), CheckError> {
        for bound in bounds {
            for ty in &bound.arguments {
                self.validate_type(ty, available, cursor)?;
            }
            let declaration = self.contracts[bound.contract.0].as_ref().unwrap();
            self.bound_evidence(&declaration.bounds, &bound.arguments, available, cursor)?;
        }
        Ok(())
    }

    fn validate_member_signatures(
        &self,
        owner: crate::semantics::TypeId,
    ) -> Result<(), CheckError> {
        let available = &self.declarations[owner.0].bounds;
        self.validate_bound_arguments(available, available, None)?;
        let Some(super::MemberState::Checked(checked)) = &self.members[owner.0] else {
            return Ok(());
        };
        for ty in checked.native_constructor.iter().flatten() {
            self.validate_type(ty, available, None)?;
        }
        for member in &checked.members {
            let mut available = available.clone();
            let bounds = self.member_bounds(owner, &member.type_parameters)?;
            available.extend(bounds);
            self.validate_bound_arguments(&available, &available, None)?;
            self.validate_type(&member.ty, &available, None)?;
        }
        Ok(())
    }

    fn check_evidence_dependencies(
        &mut self,
        evidence: &ContractEvidence,
    ) -> Result<(), CheckError> {
        match evidence {
            ContractEvidence::Implementation {
                function, bounds, ..
            } => {
                self.record_checked_dependency(super::Definition::Binding(*function));
                if let super::State::Failed(failure) = self.bindings[function.0].state {
                    return Err(self.propagate_failure(failure));
                }
                for bound in bounds {
                    self.check_evidence_dependencies(bound)?;
                }
            }
            ContractEvidence::Union(cases) => {
                for (_, implementation) in cases {
                    self.check_evidence_dependencies(implementation)?;
                }
            }
            ContractEvidence::Parameter { .. } => {}
        }
        Ok(())
    }

    fn implementation_scope(&self) -> ImplementationScope<'_> {
        ImplementationScope {
            contracts: self.contracts,
            declarations: self.declarations,
            implementations: &self.implementations,
        }
    }
}

struct ImplementationScope<'a> {
    contracts: &'a [Option<crate::semantics::ContractDeclaration>],
    declarations: &'a [crate::semantics::TypeDeclaration],
    implementations: &'a [&'a crate::semantics::ContractImplementation],
}

impl ImplementationScope<'_> {
    fn contract_evidence(
        &self,
        receiver: &Type,
        contract: ContractId,
        arguments: &[Type],
        available: &[ContractBound],
        cursor: Option<Cursor>,
        active: &mut Vec<(ValueId, Type, Vec<Type>)>,
    ) -> Result<ContractEvidence, CheckError> {
        // Bound both nesting and argument expansion (for example Pair<R, R>).
        // Hitting a resource limit does not establish a cycle.
        if !active.is_empty()
            && (active.len() >= 128
                || std::iter::once(receiver)
                    .chain(arguments)
                    .map(type_nodes)
                    .sum::<usize>()
                    > 16384)
        {
            return Err(CheckError::ImplementationSearchLimit {
                contract: self.contracts[contract.0]
                    .as_ref()
                    .unwrap()
                    .name
                    .to_string(),
                cursor,
            });
        }
        if let Type::Union(_) = receiver {
            let mut alternatives = Vec::new();
            collect_alternatives(&mut alternatives, receiver.clone());
            return alternatives
                .into_iter()
                .map(|receiver| {
                    let evidence = self.contract_evidence(
                        &receiver, contract, arguments, available, cursor, active,
                    )?;
                    Ok((receiver, evidence))
                })
                .collect::<Result<_, _>>()
                .map(ContractEvidence::Union);
        }
        if let Type::Named {
            target: TypeTarget::Parameter(parameter),
            ..
        } = receiver
            && available.iter().any(|bound| {
                bound.parameter == *parameter
                    && bound.contract == contract
                    && same_types(&bound.arguments, arguments)
            })
        {
            return Ok(ContractEvidence::Parameter {
                parameter: *parameter,
                contract,
                arguments: arguments.to_vec(),
            });
        }
        let Some((implementation, parameters)) = self
            .implementations
            .iter()
            .filter(|implementation| implementation.contract == contract)
            .find_map(|implementation| {
                implementation_arguments(implementation, receiver, arguments)
                    .map(|parameters| (implementation, parameters))
            })
        else {
            return Err(CheckError::MissingImplementation {
                contract: self.describe_contract(contract, arguments),
                receiver: super::describe_type(self.declarations, receiver),
                cursor,
            });
        };
        if active.iter().any(|(function, previous, args)| {
            *function == implementation.function
                && super::same_type(previous, receiver)
                && same_types(args, arguments)
        }) {
            return Err(CheckError::CyclicImplementation {
                contract: self.describe_contract(contract, arguments),
                receiver: super::describe_type(self.declarations, receiver),
                cursor,
            });
        }
        active.push((
            implementation.function,
            receiver.clone(),
            arguments.to_vec(),
        ));
        let bounds = implementation
            .bounds
            .iter()
            .map(|bound| {
                let arguments: Vec<_> = bound
                    .arguments
                    .iter()
                    .map(|ty| substitute(ty, &parameters))
                    .collect();
                self.contract_evidence(
                    &parameters[bound.parameter],
                    bound.contract,
                    &arguments,
                    available,
                    cursor,
                    active,
                )
            })
            .collect::<Result<Vec<_>, _>>();
        active.pop();
        Ok(ContractEvidence::Implementation {
            function: implementation.function,
            type_arguments: parameters,
            bounds: bounds?,
        })
    }

    fn describe_contract(&self, id: ContractId, arguments: &[Type]) -> String {
        let name = &self.contracts[id.0]
            .as_ref()
            .expect("a required contract was checked")
            .name;
        if arguments.is_empty() {
            name.to_string()
        } else {
            let arguments: Vec<_> = arguments
                .iter()
                .map(|ty| super::describe_type(self.declarations, ty))
                .collect();
            format!("{name}<{}>", arguments.join(", "))
        }
    }
}

fn type_nodes(ty: &Type) -> usize {
    1 + match ty {
        Type::Named { arguments, .. } | Type::Union(arguments) => {
            arguments.iter().map(type_nodes).sum()
        }
        Type::Array(item) => type_nodes(item),
        Type::Function { parameters, result } => {
            parameters.iter().map(type_nodes).sum::<usize>() + type_nodes(result)
        }
    }
}
