use super::{ModuleScope, ResolvedBinding, ResolvedBindingBody, TypeScope, resolve_type};
use crate::semantics::{
    ContractBound, ContractDeclaration, ContractImplementation, ResolveError, Type,
    TypeDeclaration, ValueId,
};
use crate::syntax::{ContractRef, Module, ModuleItem, TypeArgument, TypeParameter};
use std::collections::HashSet;

pub(super) fn resolve_contracts<'a>(
    root: &'a Module,
    scope: &ModuleScope<'a>,
    types: &mut [TypeDeclaration],
    count: usize,
    bindings: &mut Vec<ResolvedBinding<'a>>,
    errors: &mut Vec<ResolveError>,
) -> (
    Vec<Option<ContractDeclaration>>,
    Vec<ResolvedImplementation<'a>>,
) {
    let mut contracts: Vec<_> = (0..count).map(|_| None).collect();
    let mut implementations = Vec::new();
    visit_modules(root, scope, &mut Vec::new(), &mut |module, scope, path| {
        let mut seen = HashSet::new();
        for item in &module.items {
            match &item.item {
                ModuleItem::Contract {
                    name,
                    parameters,
                    result,
                } if seen.insert(name.as_str()) => {
                    let parameters = parameters.as_deref().unwrap_or_default();
                    match resolve_type(result, parameters, scope, types) {
                        Ok(result) => {
                            contracts[scope.contracts[name.as_str()].0] =
                                Some(ContractDeclaration {
                                    name: name.as_str().into(),
                                    parameter_count: parameters.len(),
                                    bounds: vec![],
                                    result,
                                });
                        }
                        Err(error) => errors.push(error),
                    }
                }
                ModuleItem::Impl {
                    parameters,
                    target,
                    contract,
                    body,
                } => {
                    implementations.push((
                        scope,
                        path.to_vec(),
                        parameters.as_deref(),
                        target,
                        contract,
                        body.as_ref(),
                    ));
                }
                _ => {}
            }
        }
    });

    // Names and arities of all contracts are available, including forward references.
    visit_modules(root, scope, &mut Vec::new(), &mut |module, scope, _| {
        let mut seen = HashSet::new();
        for item in &module.items {
            let (name, parameters) = match &item.item {
                ModuleItem::TypeDeclaration {
                    name, parameters, ..
                }
                | ModuleItem::TypeDefinition {
                    name, parameters, ..
                }
                | ModuleItem::Contract {
                    name, parameters, ..
                } => (name, parameters),
                _ => continue,
            };
            if !seen.insert((
                matches!(item.item, ModuleItem::Contract { .. }),
                name.as_str(),
            )) {
                continue;
            }
            let parameters = parameters.iter().flatten().collect::<Vec<_>>();
            let bounds = resolve_bounds(
                &TypeScope {
                    scope,
                    declarations: types,
                    parameters: &parameters,
                },
                &contracts,
                0,
            );
            match bounds {
                Ok(bounds) if matches!(item.item, ModuleItem::Contract { .. }) => {
                    if let Some(declaration) = &mut contracts[scope.contracts[name.as_str()].0] {
                        declaration.bounds = bounds;
                    }
                }
                Ok(bounds) => types[scope.types[name.as_str()].0].bounds = bounds,
                Err(error) => errors.push(error),
            }
        }
    });

    let first_implementation = bindings.len();
    let implementations = implementations
        .into_iter()
        .filter_map(|(scope, path, parameters, target, reference, body)| {
            let parameters = parameters.unwrap_or_default();
            let name = reference
                .name
                .as_slice()
                .last()
                .expect("a contract reference has a name");
            let resolved = (|| {
                let contract = scope.contract_id(reference)?;
                let Some(declaration) = &contracts[contract.0] else {
                    return Ok(None);
                };
                let receiver = resolve_type(target, parameters, scope, types)?;
                if matches!(receiver, Type::Union(_)) {
                    return Err(ResolveError::UnionImplementation {
                        cursor: name.cursor,
                    });
                }
                let arguments = resolve_arguments(
                    reference,
                    scope,
                    types,
                    parameters,
                    declaration.parameter_count,
                )?;
                let mut seen = HashSet::new();
                for (index, parameter) in parameters.iter().enumerate() {
                    let name = &parameter.name;
                    if !seen.insert(name.as_str()) {
                        return Err(ResolveError::DuplicateImplementationParameter {
                            name: name.as_str().into(),
                            cursor: name.cursor,
                        });
                    }
                    let is_parameter = |position| position == index;
                    if !receiver.references_parameter(&is_parameter)
                        && !arguments
                            .iter()
                            .any(|ty| ty.references_parameter(&is_parameter))
                    {
                        return Err(ResolveError::UnconstrainedImplementationParameter {
                            name: name.as_str().into(),
                            cursor: name.cursor,
                        });
                    }
                }
                let bounds = resolve_bounds(
                    &TypeScope {
                        scope,
                        declarations: types,
                        parameters: &parameters.iter().collect::<Vec<_>>(),
                    },
                    &contracts,
                    0,
                )?;
                Ok(Some(ContractImplementation {
                    parameter_count: parameters.len(),
                    bounds,
                    contract,
                    arguments,
                    receiver,
                    function: ValueId(bindings.len()),
                }))
            })();
            match resolved {
                Ok(Some(implementation)) => {
                    bindings.push(ResolvedBinding {
                        name,
                        parameters,
                        body: ResolvedBindingBody::Implementation {
                            index: implementation.function.0 - first_implementation,
                            body,
                        },
                    });
                    Some(ResolvedImplementation {
                        implementation,
                        path,
                        reference,
                    })
                }
                Ok(None) => None,
                Err(error) => {
                    errors.push(error);
                    None
                }
            }
        })
        .collect();
    (contracts, implementations)
}

pub(crate) struct ResolvedImplementation<'a> {
    pub(crate) implementation: ContractImplementation,
    pub(crate) path: Vec<&'a str>,
    pub(crate) reference: &'a ContractRef,
}

fn resolve_arguments(
    reference: &ContractRef,
    scope: &ModuleScope<'_>,
    types: &[TypeDeclaration],
    parameters: &[TypeParameter],
    count: usize,
) -> Result<Vec<Type>, ResolveError> {
    let parameters: Vec<_> = parameters.iter().collect();
    let type_scope = TypeScope {
        scope,
        declarations: types,
        parameters: &parameters,
    };
    resolve_contract_arguments(reference, &type_scope, count)
}

pub(in crate::semantics::analyzer) fn resolve_bounds(
    scope: &TypeScope<'_, '_, '_>,
    contracts: &[Option<ContractDeclaration>],
    first: usize,
) -> Result<Vec<ContractBound>, ResolveError> {
    let mut bounds = Vec::new();
    for (parameter, source) in scope.parameters.iter().enumerate().skip(first) {
        for reference in &source.bounds {
            let contract = scope.scope.contract_id(reference)?;
            let Some(declaration) = &contracts[contract.0] else {
                continue;
            };
            let arguments =
                resolve_contract_arguments(reference, scope, declaration.parameter_count)?;
            let bound = ContractBound {
                parameter,
                contract,
                arguments,
            };
            if !bounds.contains(&bound) {
                bounds.push(bound);
            }
        }
    }
    Ok(bounds)
}

fn resolve_contract_arguments(
    reference: &ContractRef,
    scope: &TypeScope<'_, '_, '_>,
    count: usize,
) -> Result<Vec<Type>, ResolveError> {
    let name = reference
        .name
        .as_slice()
        .last()
        .expect("a contract reference has a name");
    let (_, path) = reference.name.as_slice().split_last().unwrap();
    let alias = scope
        .scope
        .module_path(path)?
        .alias_applications
        .get(name.as_str());
    if let Some(alias) = alias {
        alias.check_target_arity(name, count)?;
    }
    let count = alias.map_or(count, |alias| alias.parameters.len());
    let arguments = reference.arguments.as_deref().unwrap_or_default();
    let inputs = scope
        .explicit_type_arguments(name, Some(arguments), count, name.cursor)?
        .expect("arguments were supplied")
        .into_iter()
        .zip(arguments)
        .map(|(resolved, argument)| match argument {
            TypeArgument::Infer(cursor) => {
                Err(ResolveError::UnresolvedTypeArgument { cursor: *cursor })
            }
            _ => Ok(resolved.expect("the argument is an explicit type")),
        })
        .collect::<Result<Vec<_>, _>>()?;
    if let Some(alias) = alias {
        let args = alias.expand(name, &inputs)?;
        scope.record_alias_use(alias, inputs, name.cursor);
        Ok(args)
    } else {
        Ok(inputs)
    }
}

fn visit_modules<'a, 's>(
    module: &'a Module,
    scope: &'s ModuleScope<'a>,
    path: &mut Vec<&'a str>,
    visit: &mut impl FnMut(&'a Module, &'s ModuleScope<'a>, &[&'a str]),
) {
    visit(module, scope, path);
    let mut seen = HashSet::new();
    for item in &module.items {
        if let ModuleItem::Module { name, body } = &item.item
            && let Some(child) = scope.modules.get(name.as_str())
            && seen.insert(name.as_str())
        {
            path.push(name.as_str());
            visit_modules(body, child, path, visit);
            path.pop();
        }
    }
}
