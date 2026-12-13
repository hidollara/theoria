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
        let name = &reference.name;
        let declaration =
            self.contracts[contract.0]
                .as_ref()
                .ok_or_else(|| ResolveError::UnknownContract {
                    name: name.as_str().into(),
                    cursor,
                })?;
        let arguments = if let Some(solved) = self.solved_type_arguments(name) {
            solved.to_vec()
        } else {
            let parsed = self.type_scope().explicit_type_arguments(
                name,
                reference.type_arguments.as_deref(),
                declaration.parameter_count,
                cursor,
            )?;
            parsed
                .unwrap_or_else(|| vec![None; declaration.parameter_count])
                .into_iter()
                .collect::<Option<Vec<_>>>()
                .ok_or_else(|| CheckError::CannotInferContractArguments {
                    contract: name.as_str().into(),
                    cursor,
                })?
        };
        let result = substitute(&declaration.result, &arguments);
        let receiver = self.check_expr(receiver, None, cursor)?;
        let bounds = resolve_bounds(&self.type_scope(), self.contracts, 0)?;
        let evidence = self.contract_evidence(
            &receiver.ty,
            contract,
            &arguments,
            &bounds,
            cursor,
            &mut Vec::new(),
        )?;
        self.check_evidence_dependencies(&evidence)?;
        Ok(TypedExpr {
            ty: result,
            kind: ExprKind::ContractCall {
                receiver: Box::new(receiver),
                evidence,
            },
        })
    }

    pub(super) fn record_binding_bounds(&mut self, id: ValueId) -> Result<(), ResolveError> {
        if self.checked_bounds.contains_key(&id) {
            return Ok(());
        }
        let bounds = self.binding_bounds(id)?;
        if !bounds.is_empty() {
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
        let ExprKind::Reference(id) = target.kind else {
            return Ok(target);
        };
        let required = self.binding_bounds(id)?;
        if required.is_empty() {
            return Ok(target);
        }
        let available = resolve_bounds(&self.type_scope(), self.contracts, 0)?;
        let evidence = required
            .iter()
            .map(|bound| {
                self.contract_evidence(
                    &substitutions[bound.parameter],
                    bound.contract,
                    &bound
                        .arguments
                        .iter()
                        .map(|ty| substitute(ty, substitutions))
                        .collect::<Vec<_>>(),
                    &available,
                    cursor,
                    &mut Vec::new(),
                )
            })
            .collect::<Result<Vec<_>, _>>()?;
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

    fn contract_evidence(
        &self,
        receiver: &Type,
        contract: ContractId,
        arguments: &[Type],
        available: &[ContractBound],
        cursor: Option<Cursor>,
        active: &mut Vec<(ValueId, usize)>,
    ) -> Result<ContractEvidence, CheckError> {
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
                receiver: self.describe(receiver),
                cursor,
            });
        };
        let size = type_size(receiver) + arguments.iter().map(type_size).sum::<usize>();
        // Reusing a rule needs a smaller goal, so both repeated and expanding requirements stop.
        if active
            .iter()
            .rev()
            .find(|(function, _)| *function == implementation.function)
            .is_some_and(|(_, previous_size)| size >= *previous_size)
        {
            return Err(CheckError::CyclicImplementation {
                contract: self.describe_contract(contract, arguments),
                receiver: self.describe(receiver),
                cursor,
            });
        }
        active.push((implementation.function, size));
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
            let arguments: Vec<_> = arguments.iter().map(|ty| self.describe(ty)).collect();
            format!("{name}<{}>", arguments.join(", "))
        }
    }
}

fn type_size(ty: &Type) -> usize {
    1 + match ty {
        Type::Named { arguments, .. } | Type::Union(arguments) => {
            arguments.iter().map(type_size).sum()
        }
        Type::Array(item) => type_size(item),
        Type::Function { parameters, result } => {
            parameters.iter().map(type_size).sum::<usize>() + type_size(result)
        }
    }
}
