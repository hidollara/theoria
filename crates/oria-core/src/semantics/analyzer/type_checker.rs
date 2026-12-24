mod branch;
mod constraint_context;
mod constraints;
mod contracts;
mod definitions;
mod expression;
mod generic;
pub(super) use generic::substitute;
mod inference;
mod members;

use self::constraints::{ApplicationTypes, BindingSolution, Signature};
use self::inference::ParameterRequirements;
use self::members::{MemberState, TypeCandidates};
use super::Definition;
use super::name_resolver::{
    CallArgument, ModuleScope, ResolvedBinding, ResolvedBindingBody, ResolvedModule, ResolvedType,
    TypeScope, ValueTargets,
};
use crate::semantics::library::{
    Binding, BindingBody, CheckedMembers, ExprKind, LocalBinding, MemberDeclaration, TypedExpr,
};
use crate::semantics::{CheckError, Library, Type, TypeDeclaration, TypeId, TypeTarget, ValueId};
#[cfg(test)]
use crate::semantics::{ResolveError, analyze};
use crate::{Cursor, syntax};
use std::{collections::HashMap, rc::Rc};

#[cfg(test)]
pub(super) fn check_bindings(module: &syntax::Module) -> Result<Library, CheckError> {
    analyze(module).map_err(|mut errors| errors.remove(0))
}

/// Infer omitted types, check type constraints, and build the typed library.
pub(super) fn elaborate(module: ResolvedModule<'_>) -> Result<Library, Vec<CheckError>> {
    let ResolvedModule {
        declarations,
        scope,
        mut bindings,
        default_owners,
        named_bindings,
        contracts,
        implementations,
        members,
        targets: value_targets,
        dependencies,
        constructor_ids_start,
        errors,
    } = module;
    let binding_count = bindings.len();
    let type_count = declarations.len();
    let (type_scopes, mut value_scopes) = scope.definition_scopes(type_count, named_bindings);
    value_scopes.extend(
        implementations
            .iter()
            .map(|implementation| scope.descendant(&implementation.path)),
    );
    for owner in default_owners {
        value_scopes.push(match owner {
            Definition::Binding(id) => value_scopes[id.0],
            Definition::Type(id) => type_scopes[id.0],
        });
    }
    let default_inputs: HashMap<_, _> = bindings
        .iter_mut()
        .enumerate()
        .filter_map(|(index, binding)| {
            if let ResolvedBindingBody::Default { inputs, .. } = &mut binding.body {
                Some((ValueId(index), std::mem::take(inputs)))
            } else {
                None
            }
        })
        .collect();
    // Reserve identities before checking any expressions so defaults may call each other.
    let mut default_parameters: Vec<_> = value_targets
        .parameters_with_defaults()
        .filter(|id| !value_targets.declared_default_functions.contains_key(id))
        .collect();
    default_parameters.sort_unstable_by_key(|id| id.0);
    let generated_start = constructor_ids_start + type_count;
    let next_value_id = generated_start + default_parameters.len();
    let default_functions = default_parameters
        .into_iter()
        .enumerate()
        .map(|(index, parameter)| (parameter, ValueId(generated_start + index)))
        .chain(
            value_targets
                .declared_default_functions
                .iter()
                .map(|(&parameter, &helper)| (parameter, helper)),
        )
        .collect();
    let mut checker = TypeChecker {
        declarations: &declarations,
        members: members
            .into_iter()
            .map(|member| {
                member.map(|member| match member {
                    ResolvedType::Definition(body) => MemberState::Pending(body),
                    ResolvedType::Declaration {
                        constructor,
                        members,
                        ..
                    } => MemberState::Checked(CheckedMembers {
                        native_constructor: constructor,
                        members,
                        definition: None,
                    }),
                    ResolvedType::Failed(error) => MemberState::Failed(error),
                })
            })
            .collect(),
        type_candidates: (0..type_count).map(|_| TypeCandidates::default()).collect(),
        type_signatures: HashMap::new(),
        constructor_ids_start,
        next_value_id,
        default_functions,
        default_inputs,
        generated_defaults: HashMap::new(),
        scope: &scope,
        contracts: &contracts,
        checked_bounds: HashMap::new(),
        alias_bounds: HashMap::new(),
        implementations: implementations
            .iter()
            .map(|resolved| &resolved.implementation)
            .collect(),
        type_scopes,
        value_scopes,
        type_parameters: Vec::new(),
        bindings: bindings
            .into_iter()
            .map(
                |ResolvedBinding {
                     name,
                     parameters,
                     body,
                 }| {
                    let (state, expected) = match body {
                        ResolvedBindingBody::Default { expr, result, .. } => {
                            (State::Pending(expr), Some(result))
                        }
                        ResolvedBindingBody::Declaration(ty) => (State::Declared(ty), None),
                        ResolvedBindingBody::Definition(expr) => (State::Pending(expr), None),
                        ResolvedBindingBody::Failed(error) => (State::Failed(error), None),
                        ResolvedBindingBody::Implementation { index, body } => {
                            let implementation = &implementations[index].implementation;
                            let declaration = contracts[implementation.contract.0]
                                .as_ref()
                                .expect("the contract of an implementation was resolved");
                            let ty = Type::Function {
                                parameters: vec![implementation.receiver.clone()],
                                result: Box::new(generic::substitute(
                                    &declaration.result,
                                    &implementation.arguments,
                                )),
                            };
                            match body {
                                Some(body) => (State::Pending(body), Some(ty)),
                                None => (State::Declared(ty), None),
                            }
                        }
                    };
                    BindingEntry {
                        name,
                        parameters,
                        enclosing_type_parameters: Vec::new(),
                        state,
                        expected,
                    }
                },
            )
            .collect(),
        local_bindings: HashMap::new(),
        local_solutions: HashMap::new(),
        signatures: (0..binding_count).map(|_| None).collect(),
        incomplete_dependencies: vec![vec![]; binding_count],
        checked_dependents: vec![vec![]; binding_count + type_count],
        checking_definition: None,
        value_targets,
        local_types: HashMap::new(),
        parameter_requirements: HashMap::new(),
        binding_solution: None,
        diagnostic_applications: ApplicationTypes::new(),
        errors: errors.into_iter().map(CheckError::Resolve).collect(),
        propagated_failure: None,
    };
    let mut implementations_by_contract: HashMap<_, Vec<_>> = HashMap::new();
    for resolved in &implementations {
        let implementation = &resolved.implementation;
        let others = implementations_by_contract
            .entry(implementation.contract)
            .or_default();
        if others
            .iter()
            .any(|other: &&crate::semantics::ContractImplementation| {
                constraints::implementations_overlap(other, implementation)
            })
        {
            let name = resolved.reference.name.as_slice().last().unwrap();
            let error = CheckError::DuplicateImplementation {
                contract: name.as_str().into(),
                receiver: checker.describe(&implementation.receiver),
                cursor: name.cursor,
            };
            checker.propagated_failure = None;
            checker.fail_module_binding(implementation.function, &error);
        } else {
            others.push(implementation);
        }
    }
    for index in 0..binding_count {
        let id = ValueId(index);
        if !matches!(checker.bindings[index].state, State::Failed(_))
            && let Err(error) = checker.record_binding_bounds(id)
        {
            checker.propagated_failure = None;
            checker.fail_module_binding(id, &error);
        }
    }
    checker.validate_signatures();
    checker.check_definitions(&dependencies);
    checker.validate_alias_uses();
    if !checker.errors.is_empty() {
        return Err(checker.errors);
    }
    checker.close_default_functions(named_bindings);
    let mut bindings: Vec<_> = checker
        .bindings
        .into_iter()
        .enumerate()
        .map(|(index, binding)| Binding {
            name: binding.name.as_str().into(),
            body: match binding.state {
                State::Declared(ty) => BindingBody::Declaration(ty),
                State::Checked(expr) => BindingBody::Definition(
                    if let Some(inputs) = checker.default_inputs.remove(&ValueId(index)) {
                        TypedExpr {
                            ty: Type::Function {
                                parameters: inputs.iter().map(|(_, ty)| ty.clone()).collect(),
                                result: Box::new(expr.ty.clone()),
                            },
                            kind: ExprKind::Lambda {
                                parameters: inputs.into_iter().map(|(id, _)| id).collect(),
                                body: Box::new(expr),
                            },
                        }
                    } else {
                        expr
                    },
                ),
                _ => unreachable!("each definition has been checked"),
            },
        })
        .collect();
    let members: Vec<_> = checker
        .members
        .into_iter()
        .map(|member| match member {
            Some(MemberState::Checked(members)) => Some(members),
            _ => unreachable!("each type has been checked"),
        })
        .collect();
    let mut generated_bindings: Vec<_> = checker.generated_defaults.into_iter().collect();
    generated_bindings.extend(
        bindings
            .drain(named_bindings..)
            .enumerate()
            .map(|(index, binding)| (ValueId(named_bindings + index), binding)),
    );
    generated_bindings.sort_unstable_by_key(|(id, _)| id.0);
    let bounds = checker.checked_bounds;
    let exports = scope.exports(&checker.alias_bounds);
    Ok(Library::new(
        declarations,
        members,
        bindings,
        generated_bindings,
        exports,
        crate::semantics::contract::Contracts {
            declarations: contracts
                .into_iter()
                .map(|contract| contract.expect("each contract was resolved"))
                .collect(),
            implementations: implementations
                .into_iter()
                .map(|resolved| resolved.implementation)
                .collect(),
            bounds,
        },
    ))
}

struct BindingEntry<'a> {
    name: &'a syntax::Identifier,
    parameters: &'a [syntax::TypeParameter],
    enclosing_type_parameters: Vec<&'a syntax::TypeParameter>,
    state: State<'a>,
    expected: Option<Type>,
}

#[derive(Clone, Copy)]
struct CallSite<'a> {
    name: &'a syntax::Identifier,
    type_arguments: Option<&'a [syntax::TypeArgument]>,
}

#[derive(Clone)]
struct CallArguments<I> {
    arity: usize,
    /// Expressions with their parameter indices, in ascending order.
    supplied: I,
}

impl CallArguments<()> {
    fn positional(
        arguments: &[syntax::Expr],
    ) -> CallArguments<impl Iterator<Item = (usize, CallArgument<'_>)> + Clone> {
        CallArguments {
            arity: arguments.len(),
            supplied: arguments
                .iter()
                .enumerate()
                .map(|(index, expr)| (index, CallArgument::Expr(expr))),
        }
    }
}

impl<'a> From<&'a syntax::NameReference> for CallSite<'a> {
    fn from(reference: &'a syntax::NameReference) -> Self {
        Self {
            name: &reference.name,
            type_arguments: reference.type_arguments.as_deref(),
        }
    }
}

enum State<'a> {
    Pending(&'a syntax::Expr),
    Inferring,
    Declared(Type),
    Checked(TypedExpr),
    Failed(usize),
}

struct TypeChecker<'a, 's> {
    default_inputs: HashMap<ValueId, Vec<(ValueId, Type)>>,
    declarations: &'s [TypeDeclaration],
    members: Vec<Option<MemberState<'a>>>,
    type_candidates: Vec<TypeCandidates>,
    type_signatures: HashMap<ValueId, (TypeId, Rc<Signature>)>,
    constructor_ids_start: usize,
    next_value_id: usize,
    default_functions: HashMap<ValueId, ValueId>,
    generated_defaults: HashMap<ValueId, Binding>,
    scope: &'s ModuleScope<'a>,
    contracts: &'s [Option<crate::semantics::ContractDeclaration>],
    alias_bounds: HashMap<*const syntax::Identifier, Vec<crate::semantics::ContractBound>>,
    checked_bounds: HashMap<ValueId, Vec<crate::semantics::ContractBound>>,
    implementations: Vec<&'s crate::semantics::ContractImplementation>,
    type_scopes: Vec<&'s ModuleScope<'a>>,
    value_scopes: Vec<&'s ModuleScope<'a>>,

    type_parameters: Vec<&'a syntax::TypeParameter>,
    bindings: Vec<BindingEntry<'a>>,
    local_bindings: HashMap<ValueId, BindingEntry<'a>>,
    local_solutions: HashMap<ValueId, BindingSolution>,
    signatures: Vec<Option<Signature>>,
    incomplete_dependencies: Vec<Vec<(ValueId, Option<Cursor>)>>,
    checked_dependents: Vec<Vec<Definition>>,
    checking_definition: Option<Definition>,
    value_targets: ValueTargets<'a>,
    local_types: HashMap<ValueId, Type>,
    parameter_requirements: HashMap<ValueId, ParameterRequirements>,
    binding_solution: Option<BindingSolution>,
    diagnostic_applications: ApplicationTypes,
    errors: Vec<CheckError>,
    propagated_failure: Option<usize>,
}

impl<'a, 's> TypeChecker<'a, 's> {
    fn fail_module_binding(&mut self, id: ValueId, error: &CheckError) {
        let failure = self.record_failure(error);
        self.fail_definition(Definition::Binding(id), failure);
    }

    fn definition_index(&self, definition: Definition) -> usize {
        match definition {
            Definition::Binding(id) => id.0,
            Definition::Type(id) => self.bindings.len() + id.0,
        }
    }

    fn record_checked_dependency(&mut self, definition: Definition) {
        if let Some(dependent) = self.checking_definition
            && dependent != definition
        {
            let index = self.definition_index(definition);
            let dependents = &mut self.checked_dependents[index];
            if !dependents.contains(&dependent) {
                dependents.push(dependent);
            }
        }
    }

    fn fail_definition(&mut self, definition: Definition, failure: usize) {
        self.set_definition_failure(definition, failure);
        let mut pending = vec![definition];
        while let Some(definition) = pending.pop() {
            let index = self.definition_index(definition);
            for edge in 0..self.checked_dependents[index].len() {
                let dependent = self.checked_dependents[index][edge];
                let checked = match dependent {
                    Definition::Binding(id) => {
                        matches!(self.bindings[id.0].state, State::Checked(_))
                    }
                    Definition::Type(id) => {
                        matches!(self.members[id.0], Some(MemberState::Checked(_)))
                    }
                };
                if checked {
                    self.set_definition_failure(dependent, failure);
                    pending.push(dependent);
                }
            }
        }
    }

    fn set_definition_failure(&mut self, definition: Definition, failure: usize) {
        match definition {
            Definition::Binding(id) => self.bindings[id.0].state = State::Failed(failure),
            Definition::Type(id) => self.members[id.0] = Some(MemberState::Failed(failure)),
        }
    }

    fn in_binding_scope<T>(
        &mut self,
        id: ValueId,
        check: impl FnOnce(&mut Self) -> Result<T, CheckError>,
    ) -> Result<T, CheckError> {
        self.propagated_failure = None;
        let binding = &self.bindings[id.0];
        let previous_definition = self.checking_definition.replace(Definition::Binding(id));
        let parameters = binding.parameters.iter().collect();
        let previous_parameters = std::mem::replace(&mut self.type_parameters, parameters);
        if let Some(inputs) = self.default_inputs.get(&id) {
            self.local_types.extend(inputs.iter().cloned());
        }
        let result = check(self);
        if let Some(inputs) = self.default_inputs.get(&id) {
            for (parameter, _) in inputs {
                self.local_types.remove(parameter);
            }
        }
        self.checking_definition = previous_definition;
        self.type_parameters = previous_parameters;
        result
    }

    fn local_id(&self, name: &syntax::Identifier) -> ValueId {
        self.value_targets.local_id(name)
    }

    fn binding(&self, id: ValueId) -> Option<&BindingEntry<'a>> {
        self.bindings
            .get(id.0)
            .or_else(|| self.local_bindings.get(&id))
    }

    fn binding_mut(&mut self, id: ValueId) -> &mut BindingEntry<'a> {
        self.bindings
            .get_mut(id.0)
            .or_else(|| self.local_bindings.get_mut(&id))
            .expect("a resolved binding is in scope")
    }

    fn propagate_failure(&mut self, failure: usize) -> CheckError {
        self.propagated_failure = Some(failure);
        self.errors[failure].clone()
    }

    fn record_failure(&mut self, error: &CheckError) -> usize {
        let id = self
            .propagated_failure
            .filter(|&id| &self.errors[id] == error)
            .unwrap_or_else(|| {
                let id = self.errors.len();
                self.errors.push(error.clone());
                id
            });
        self.propagated_failure = Some(id);
        id
    }

    fn describe(&self, ty: &Type) -> String {
        describe_type(self.declarations, ty)
    }
}

fn describe_type(declarations: &[TypeDeclaration], ty: &Type) -> String {
    let list = |types: &[Type], delimiter| {
        types
            .iter()
            .map(|ty| describe_type(declarations, ty))
            .collect::<Vec<_>>()
            .join(delimiter)
    };
    match ty {
        Type::Named { target, arguments } => {
            let name = match target {
                TypeTarget::Declaration(id) => declarations[id.0].name.to_string(),
                TypeTarget::Parameter(index) => format!("type parameter {}", index + 1),
            };
            if arguments.is_empty() {
                name
            } else {
                format!("{name}<{}>", list(arguments, ", "))
            }
        }
        Type::Array(item) => format!("*{}", describe_type(declarations, item)),
        Type::Function { parameters, result } => {
            format!(
                "[{}] {}",
                list(parameters, ", "),
                describe_type(declarations, result)
            )
        }
        Type::Union(items) if items.is_empty() => "!".into(),
        Type::Union(items) => list(items, " | "),
    }
}

fn union_type(mut alternatives: Vec<Type>) -> Type {
    if alternatives.len() == 1 {
        alternatives.pop().unwrap()
    } else {
        Type::Union(alternatives)
    }
}

fn collect_alternatives(alternatives: &mut Vec<Type>, ty: Type) {
    if let Type::Union(items) = ty {
        for item in items {
            collect_alternatives(alternatives, item);
        }
    } else if !alternatives.iter().any(|existing| same_type(existing, &ty)) {
        alternatives.push(ty);
    }
}

fn is_assignable(actual: &Type, expected: &Type) -> bool {
    match (actual, expected) {
        (Type::Union(items), _) => items.iter().all(|item| is_assignable(item, expected)),
        (_, Type::Union(items)) => items.iter().any(|item| is_assignable(actual, item)),
        _ => same_type(actual, expected),
    }
}

fn same_type(left: &Type, right: &Type) -> bool {
    match (left, right) {
        (Type::Union(_), _) | (_, Type::Union(_)) => {
            is_assignable(left, right) && is_assignable(right, left)
        }
        (Type::Array(actual), Type::Array(expected)) => same_type(actual, expected),
        (
            Type::Named {
                target: actual_target,
                arguments: actual_arguments,
            },
            Type::Named {
                target: expected_target,
                arguments: expected_arguments,
            },
        ) => actual_target == expected_target && same_types(actual_arguments, expected_arguments),
        (
            Type::Function {
                parameters: actual_parameters,
                result: actual_result,
            },
            Type::Function {
                parameters: expected_parameters,
                result: expected_result,
            },
        ) => {
            same_types(actual_parameters, expected_parameters)
                && same_type(actual_result, expected_result)
        }
        _ => false,
    }
}

fn same_types(left: &[Type], right: &[Type]) -> bool {
    left.len() == right.len()
        && left
            .iter()
            .zip(right)
            .all(|(left, right)| same_type(left, right))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{parse_from_str, semantics::BindingType};

    pub(super) fn binding_types(module: &syntax::Module) -> Vec<BindingType> {
        check_bindings(module)
            .unwrap()
            .bindings
            .into_iter()
            .map(|binding| BindingType {
                ty: binding.ty().clone(),
                name: binding.name,
            })
            .collect()
    }

    #[test]
    fn a_call_argument_is_checked_outside_the_callees_auxiliary_scope() {
        let module = parse_from_str(
            "type Width: {} type Height: {}
             width: Width height: Height
             value = (([x] x) { width = height })(width)",
        )
        .unwrap();
        let checked = check_bindings(&module).unwrap();
        let width = checked.bindings[0].ty().clone();
        let height = checked.bindings[1].ty().clone();
        let function = Type::Function {
            parameters: vec![width.clone()],
            result: Box::new(width.clone()),
        };
        let reference = |id, ty| TypedExpr {
            ty,
            kind: ExprKind::Reference(ValueId(id)),
        };
        assert_eq!(
            checked.bindings[2].body,
            BindingBody::Definition(TypedExpr {
                ty: width.clone(),
                kind: ExprKind::Call {
                    callee: Box::new(TypedExpr {
                        ty: function.clone(),
                        kind: ExprKind::Body {
                            result: Box::new(TypedExpr {
                                ty: function,
                                kind: ExprKind::Lambda {
                                    parameters: vec![ValueId(4)],
                                    body: Box::new(reference(4, width.clone())),
                                },
                            }),
                            bindings: vec![LocalBinding {
                                id: ValueId(3),
                                expr: reference(1, height),
                            }]
                            .into(),
                        },
                    }),
                    type_arguments: vec![],
                    arguments: vec![reference(0, width)],
                },
            })
        );
    }

    #[test]
    fn a_called_lambda_can_use_a_binding_from_its_callees_scope() {
        let module = parse_from_str(
            "type Width: {}
             width: Width draw: [Width] Width
             value = (([x] render(x)) { render = draw })(width)",
        )
        .unwrap();
        let checked = check_bindings(&module).unwrap();
        assert_eq!(checked.bindings[2].ty(), checked.bindings[0].ty());
    }

    #[test]
    fn a_direct_lambda_call_can_infer_its_parameter_from_the_argument() {
        let module = parse_from_str(
            "type Width: {} width: Width
             value = ([x] x)(width)",
        )
        .unwrap();
        assert_eq!(binding_types(&module)[1].ty, binding_types(&module)[0].ty);
    }

    #[test]
    fn a_direct_lambda_call_can_infer_its_argument_from_the_body() {
        let module = parse_from_str(
            "type Width: {} use: [*Width] Width
             value = ([xs] use(xs))(*())",
        )
        .unwrap();
        assert_eq!(
            binding_types(&module)[1].ty,
            Type::Named {
                target: TypeTarget::Declaration(TypeId(0)),
                arguments: vec![],
            },
        );
    }

    #[test]
    fn a_unique_array_alternative_supplies_a_literal_type() {
        let module = parse_from_str("type A: {} type B: {} value = *(): (*A | (B | *A))").unwrap();
        let checked = check_bindings(&module).unwrap();
        let BindingBody::Definition(TypedExpr {
            kind: ExprKind::Ascribed(array),
            ..
        }) = &checked.bindings[0].body
        else {
            panic!("expected an ascribed array");
        };
        assert_eq!(
            **array,
            TypedExpr {
                ty: Type::Array(Box::new(Type::Named {
                    target: TypeTarget::Declaration(TypeId(0)),
                    arguments: vec![],
                })),
                kind: ExprKind::Array(vec![]),
            },
        );
    }

    #[test]
    fn module_exports_expose_types_values_and_tags_across_a_boundary() {
        let module = parse_from_str(
            "@export module ui {
                type Width: [] {}
                @export @tag type Panel = [width: Width] { actual = width }
                @export width = Width()
                @export @tag identity<T> = [value: T] value
                @export module shapes {
                    @export type Circle: [] {}
                }
                module internal {}
             }
             @export panel = <ui.Panel width=(ui.identity(ui.width))/>
             same: ui.Panel
             actual = panel.actual
             circle = ui.shapes.Circle()",
        )
        .unwrap();
        let library = check_bindings(&module).unwrap();
        assert_eq!(library.bindings[0].ty(), library.bindings[1].ty());
        assert_eq!(library.bindings[2].ty(), library.bindings[4].ty());
        assert_eq!(
            library.exports().value("panel"),
            Some(crate::semantics::ExportedValue::Binding(ValueId(0)))
        );
        assert_eq!(library.exports().value("actual"), None);
        let ui = library.exports().module("ui").unwrap();
        let panel = ui.type_id("Panel").unwrap();
        assert_eq!(
            ui.value("Panel"),
            Some(crate::semantics::ExportedValue::Constructor(panel))
        );
        assert_eq!(ui.type_id("Width"), None);
        assert_eq!(ui.module("internal"), None);
        assert!(ui.module("shapes").unwrap().type_id("Circle").is_some());
    }

    #[test]
    fn a_private_name_is_accessible_only_from_its_module() {
        for (suffix, expected) in [
            ("copy = ui.value", "value"),
            ("copy: ui.Leaf", "Leaf"),
            ("copy = <ui.Leaf/>", "Leaf"),
            ("copy = ui.nested.value", "nested"),
        ] {
            let source = format!(
                "module ui {{
                @tag type Leaf: [] {{}}
                value = Leaf()
                @export visible = value
                module nested {{
                    type Seed: [] {{}}
                    @export value = Seed()
                }}
            }}
            {suffix}"
            );
            let module = parse_from_str(&source).unwrap();
            assert!(matches!(
                check_bindings(&module),
                Err(CheckError::Resolve(ResolveError::PrivateName { name, .. })) if name.as_ref() == expected
            ));
        }
    }

    #[test]
    fn exporting_a_type_without_constructor_does_not_export_a_same_named_binding() {
        let module = parse_from_str(
            "module ui {
                @export type Width: {}
                Width: Width
             }
             leak = ui.Width",
        )
        .unwrap();
        assert!(matches!(
            check_bindings(&module),
            Err(CheckError::Resolve(ResolveError::PrivateName { name, .. })) if name.as_ref() == "Width"
        ));
    }

    #[test]
    fn an_exported_name_does_not_require_its_own_module_to_export_its_name() {
        let module = parse_from_str(
            "module ui { @export type Width: [] {} }
             width = ui.Width()",
        )
        .unwrap();
        let library = check_bindings(&module).unwrap();
        assert_eq!(library.exports().module("ui"), None);
    }

    #[test]
    fn a_contract_supplies_the_receiver_and_result_types_of_its_implementation() {
        let module = parse_from_str(
            "module ui { @export contract draw: Canvas type Canvas: [] {} @export canvas = Canvas() }
             type Panel: {}
             impl Panel: ui.draw = [panel] ui.canvas",
        )
        .unwrap();
        let library = check_bindings(&module).unwrap();
        let contract = library.implementations()[0].contract;
        assert_eq!(library.exports().module("ui"), None);
        assert_eq!(library.contract(contract).unwrap().name.as_ref(), "draw");
        let implementation = &library.implementations()[0];
        let binding = library.binding(implementation.function).unwrap();
        let result = library.contract(contract).unwrap().result.clone();
        assert_eq!(
            binding.ty(),
            &Type::Function {
                parameters: vec![implementation.receiver.clone()],
                result: Box::new(result),
            }
        );
        assert!(matches!(
            &binding.body,
            BindingBody::Definition(TypedExpr {
                kind: ExprKind::Lambda { .. },
                ..
            })
        ));
    }

    #[test]
    fn instantiated_contract_arguments_distinguish_native_implementations() {
        let module = parse_from_str(
            "type Panel: {} type Point: {} type Color: {} type Bool: {}
             @export contract eq<Rhs>: [Rhs] Bool
             impl Panel: eq<Point>
             impl Panel: eq<Color>",
        )
        .unwrap();
        let library = check_bindings(&module).unwrap();
        let implementations = library.implementations();
        assert_eq!(implementations.len(), 2);
        assert_eq!(implementations[0].contract, implementations[1].contract);
        assert_ne!(implementations[0].arguments, implementations[1].arguments);
        assert_eq!(
            Some(implementations[0].contract),
            library.exports().contract("eq")
        );
        let binding = library.binding(implementations[0].function).unwrap();
        let Type::Function { parameters, result } = binding.ty() else {
            panic!("expected a function implementation");
        };
        assert_eq!(
            parameters,
            std::slice::from_ref(&implementations[0].receiver)
        );
        let Type::Function { parameters, .. } = result.as_ref() else {
            panic!("expected the contract result to be a function");
        };
        assert_eq!(parameters, &implementations[0].arguments);
        assert!(matches!(binding.body, BindingBody::Declaration(_)));
    }

    #[test]
    fn a_generic_implementation_preserves_its_parameters_and_resolved_bounds() {
        let module = parse_from_str(
            "type Box<T> = [item: T] { value = item }
             @export contract read<T>: T
             contract compatible<Rhs>: Rhs
             impl<T: compatible<T>> Box<T>: read<T> = [box] box.value",
        )
        .unwrap();
        let library = check_bindings(&module).unwrap();
        let implementation = &library.implementations()[0];
        let t = Type::Named {
            target: TypeTarget::Parameter(0),
            arguments: vec![],
        };
        assert_eq!(implementation.parameter_count, 1);
        assert_eq!(implementation.arguments, std::slice::from_ref(&t));
        assert_eq!(
            implementation.bounds,
            [crate::semantics::ContractBound {
                parameter: 0,
                contract: crate::semantics::ContractId(1),
                arguments: vec![t.clone()],
            }]
        );
        let binding = library.binding(implementation.function).unwrap();
        assert_eq!(
            binding.ty(),
            &Type::Function {
                parameters: vec![implementation.receiver.clone()],
                result: Box::new(t),
            }
        );
    }

    #[test]
    fn implementation_overlap_considers_the_receiver_and_contract_arguments_together() {
        let source = "type Box<T>: {} type A: {} type B: {}
             contract read<T>: T
             impl<T> Box<T>: read<T>";
        let disjoint = parse_from_str(&format!("{source} impl Box<A>: read<B>")).unwrap();
        assert_eq!(
            check_bindings(&disjoint).unwrap().implementations().len(),
            2
        );

        for overlapping in ["impl Box<A>: read<A>", "impl<U> Box<U>: read<U>"] {
            let module = parse_from_str(&format!("{source} {overlapping}")).unwrap();
            assert!(matches!(
                check_bindings(&module),
                Err(CheckError::DuplicateImplementation { .. })
            ));
        }
    }

    #[test]
    fn implementation_parameters_can_be_supplied_by_contract_arguments() {
        let module = parse_from_str(
            "type Box: {} contract read<T>: T
             impl<T> Box: read<T>",
        )
        .unwrap();
        let library = check_bindings(&module).unwrap();
        assert_eq!(library.implementations()[0].parameter_count, 1);
        let missing = parse_from_str(
            "type Box: {} contract read: Box
             impl<T> Box: read",
        )
        .unwrap();
        assert!(matches!(
            check_bindings(&missing),
            Err(CheckError::Resolve(ResolveError::UnconstrainedImplementationParameter { name, .. }))
                if name.as_ref() == "T"
        ));
    }

    #[test]
    fn contract_arguments_from_the_expected_type_are_stable_when_an_impl_is_added() {
        let source = "type A: [] {} type B: {} type X: {} contract c<R>: R impl A: c<B>
            run: [[A] B] B direct = c(A()): B function = run(c)";
        for source in [source.to_owned(), format!("{source} impl A: c<X>")] {
            let library = check_bindings(&parse_from_str(&source).unwrap()).unwrap();
            let BindingBody::Definition(TypedExpr {
                kind: ExprKind::Ascribed(inner),
                ..
            }) = &library.bindings[1].body
            else {
                panic!("expected an ascribed call");
            };
            assert!(matches!(&inner.kind, ExprKind::ContractCall {
                evidence: crate::semantics::ContractEvidence::Implementation { function, .. }, ..
            } if *function == library.implementations()[0].function));
            assert_eq!(library.bindings[1].ty(), library.bindings[2].ty());
        }
    }

    #[test]
    fn implementation_heads_do_not_supply_missing_contract_arguments() {
        for source in [
            "type A: [] {} contract c<R>: R impl A: c<A> value = c(A())",
            "type A: [] {} type B: {} contract c<R>: R impl A: c<B> value = c(A()): A | B",
            "type A: [] {} type B: {} contract c<R>: B impl A: c<B> value = c(A()): B",
            "type A: {} type B: {} type X: {} type Y: {} contract c<P,Q>: P
             impl<T> A: c<T,X> impl<U> B: c<Y,U> ab: A | B value = c(ab): Y",
        ] {
            assert!(
                matches!(
                    check_bindings(&parse_from_str(source).unwrap()),
                    Err(CheckError::CannotInferContractArguments { .. })
                ),
                "{source}"
            );
        }
    }

    #[test]
    fn a_union_dispatches_with_explicit_and_contextual_contract_arguments() {
        let module = parse_from_str(
            "type A: {} type B: {} type X: {} type Y: {} contract c<P,Q>: P
            impl<T> A: c<T,X> impl<U> B: c<Y,U> ab: A | B value = c<_,X>(ab): Y",
        )
        .unwrap();
        assert!(check_bindings(&module).is_ok());
    }

    #[test]
    fn redundant_bounds_require_one_witness() {
        let module = parse_from_str("type A: {} contract c: A f<T: c & c>: [T] A").unwrap();
        let library = check_bindings(&module).unwrap();
        assert_eq!(library.contract_bounds(ValueId(0)).len(), 1);
    }

    #[test]
    fn a_type_application_requires_its_declared_bounds() {
        let module =
            parse_from_str("type A: {} contract c: A type Box<T: c>: {} value: Box<A>").unwrap();
        assert!(
            matches!(check_bindings(&module), Err(CheckError::MissingImplementation {receiver,..}) if receiver == "A")
        );
    }

    #[test]
    fn constructors_and_members_can_forward_bounds_from_their_declaration() {
        let module = parse_from_str(
            "type A: [] {} contract c: A impl A: c
            type Box<T: c> = [value: T] { apply<U: c> = [x: U] c(x) }
            result = Box(A()).apply(A())",
        )
        .unwrap();
        assert!(check_bindings(&module).is_ok());
        let missing = parse_from_str(
            "type A: [] {} contract c: A type Box: [] { apply<T: c>: [T] A }
            result = Box().apply(A())",
        )
        .unwrap();
        assert!(
            matches!(check_bindings(&missing), Err(CheckError::MissingImplementation {receiver,..}) if receiver == "A")
        );
    }

    #[test]
    fn contract_type_parameters_require_their_bounds_at_implementation_sites() {
        let module = parse_from_str(
            "type A: {} contract c<R: other>: A contract other: A
            impl A: c<A>",
        )
        .unwrap();
        assert!(
            matches!(check_bindings(&module), Err(CheckError::MissingImplementation {contract,..}) if contract == "other")
        );
    }

    #[test]
    fn shrinking_receivers_can_dispatch_with_growing_contract_arguments() {
        let module = parse_from_str(
            "type A: {} type Canvas: {} type Large<T>: {} type Panel: [] {}
            type Box<T> = [value: T] {} contract c<R>: Canvas impl<R> Panel: c<R>
            impl<T: c<Large<R>>, R> Box<T>: c<R> value = c<A>(Box(Box(Panel())))",
        )
        .unwrap();
        assert!(check_bindings(&module).is_ok());
    }

    #[test]
    fn expanding_contract_requirements_report_a_search_limit() {
        let m = parse_from_str(
            "type A: [] {} type Wrap<T>: {} contract c<R>: A
            impl<T: c<Wrap<R>>, R> T: c<R> value = c<A>(A())",
        )
        .unwrap();
        assert!(matches!(
            check_bindings(&m),
            Err(CheckError::ImplementationSearchLimit { .. })
        ));
    }

    #[test]
    fn incompatible_fixed_union_arms_keep_implementation_heads_disjoint() {
        let module = parse_from_str(
            "type A: {} type B: {} type Box<T>: {} contract c: A
            impl<T> Box<A | T>: c impl Box<B>: c",
        )
        .unwrap();
        assert!(check_bindings(&module).is_ok());
    }

    #[test]
    fn contract_calls_keep_concrete_and_union_dispatch_in_the_semantic_result() {
        let module = parse_from_str(
            "type Panel: {} type Label: {} type Canvas: {}
             contract draw: Canvas
             impl Panel: draw
             impl Label: draw
             panel: Panel value: Panel | Label
             first = draw(panel)
             second = draw(value)",
        )
        .unwrap();
        let library = check_bindings(&module).unwrap();
        let [panel, label] = library.implementations() else {
            panic!("expected two implementations")
        };
        let expected = |function| crate::semantics::ContractEvidence::Implementation {
            function,
            type_arguments: vec![],
            bounds: vec![],
        };
        let BindingBody::Definition(TypedExpr {
            kind: ExprKind::ContractCall { evidence, .. },
            ..
        }) = &library.bindings[2].body
        else {
            panic!("expected a contract call");
        };
        assert_eq!(*evidence, expected(panel.function));
        let BindingBody::Definition(TypedExpr {
            kind: ExprKind::ContractCall { evidence, .. },
            ..
        }) = &library.bindings[3].body
        else {
            panic!("expected a contract call");
        };
        assert_eq!(
            *evidence,
            crate::semantics::ContractEvidence::Union(vec![
                (panel.receiver.clone(), expected(panel.function)),
                (label.receiver.clone(), expected(label.function)),
            ])
        );
    }

    #[test]
    fn a_generic_implementation_uses_its_bound_and_resolves_it_for_concrete_calls() {
        let module = parse_from_str(
            "type Panel: {} type Canvas: {}
             type Layer<T> = [inside: T] { value = inside }
             contract draw: Canvas
             impl Panel: draw
             impl<T: draw> Layer<T>: draw = [layer] draw(layer.value)
             panel: Panel
             painted = draw(Layer(Layer(panel)))",
        )
        .unwrap();
        let library = check_bindings(&module).unwrap();
        let [panel, layer] = library.implementations() else {
            panic!("expected two implementations")
        };
        let BindingBody::Definition(TypedExpr {
            kind: ExprKind::Lambda { body, .. },
            ..
        }) = &library.binding(layer.function).unwrap().body
        else {
            panic!("expected an implementation body");
        };
        assert!(matches!(&body.kind, ExprKind::ContractCall {
            evidence: crate::semantics::ContractEvidence::Parameter { parameter: 0, contract, .. }, ..
        } if *contract == layer.contract));
        let BindingBody::Definition(TypedExpr {
            kind: ExprKind::ContractCall { evidence, .. },
            ..
        }) = &library.bindings[1].body
        else {
            panic!("expected a contract call");
        };
        use crate::semantics::ContractEvidence::Implementation;
        assert!(
            matches!(evidence, Implementation { function, bounds, .. } if *function == layer.function
            && matches!(bounds.as_slice(), [Implementation { function, bounds, .. }] if *function == layer.function
                && matches!(bounds.as_slice(), [Implementation { function, .. }] if *function == panel.function)))
        );
    }

    #[test]
    fn generic_calls_can_use_private_contracts_without_resolving_their_names_at_the_call_site() {
        let module = parse_from_str(
            "module ui {
                @export type Panel: [] {}
                type Canvas: {}
                contract draw: Canvas
                impl Panel: draw
                @export paint<T: draw> = [value: T] draw(value)
             }
             painted = ui.paint(ui.Panel())",
        )
        .unwrap();
        let library = check_bindings(&module).unwrap();
        let BindingBody::Definition(TypedExpr {
            kind: ExprKind::Call { callee, .. },
            ..
        }) = &library.bindings[0].body
        else {
            panic!("expected a call");
        };
        assert!(
            matches!(&callee.kind, ExprKind::WithContracts { evidence, .. } if evidence.len() == 1)
        );
    }

    #[test]
    fn an_unconstrained_generic_cannot_forward_a_required_contract() {
        let module = parse_from_str(
            "type Canvas: {} contract draw: Canvas
             f<T: draw> = [value: T] draw(value)
             g<T> = [value: T] f(value)",
        )
        .unwrap();
        assert!(matches!(
            check_bindings(&module),
            Err(CheckError::MissingImplementation { contract, .. }) if contract == "draw"
        ));
        let forwarding = parse_from_str(
            "type Canvas: {} contract draw: Canvas
             f<T: draw> = [value: T] draw(value)
             g<T: draw> = [value: T] f(value)",
        )
        .unwrap();
        let library = check_bindings(&forwarding).unwrap();
        assert_eq!(
            library.contract_bounds(ValueId(0)),
            library.contract_bounds(ValueId(1))
        );
        let BindingBody::Definition(TypedExpr {
            kind: ExprKind::Lambda { body, .. },
            ..
        }) = &library.bindings[1].body
        else {
            panic!("expected a lambda");
        };
        let ExprKind::Call { callee, .. } = &body.kind else {
            panic!("expected a call")
        };
        assert!(
            matches!(&callee.kind, ExprKind::WithContracts { evidence, .. }
            if matches!(evidence.as_slice(), [crate::semantics::ContractEvidence::Parameter { parameter: 0, .. }]))
        );
    }

    #[test]
    fn a_qualified_contract_call_requires_every_union_alternative_to_conform() {
        let module = parse_from_str(
            "module ui {
                @export type Panel: {}
                @export type Label: {}
                type Canvas: {}
                @export contract draw: Canvas
                impl Panel: draw
             }
             value: ui.Panel | ui.Label
             painted = ui.draw(value)",
        )
        .unwrap();
        assert!(matches!(
            check_bindings(&module),
            Err(CheckError::MissingImplementation { contract, receiver, .. })
                if contract == "draw" && receiver == "Label"
        ));
    }

    #[test]
    fn a_tag_default_can_use_the_tags_contract_bound() {
        let module = parse_from_str(
            "type Panel: {} type Canvas: {} panel: Panel
             contract draw: Canvas
             impl Panel: draw
             @tag make<T: draw> = [source: T, @default(= draw(source)) canvas: Canvas] canvas
             painted = <make source=(panel)/>",
        )
        .unwrap();
        let library = check_bindings(&module).unwrap();
        let BindingBody::Definition(TypedExpr {
            kind: ExprKind::Body { bindings, .. },
            ..
        }) = &library.bindings[2].body
        else {
            panic!("expected a lowered tag call");
        };
        let ExprKind::Call { callee, .. } = &bindings[1].expr.kind else {
            panic!("expected a call to the default");
        };
        let ExprKind::WithContracts { target, evidence } = &callee.kind else {
            panic!("expected evidence for the default");
        };
        let ExprKind::Reference(helper) = target.kind else {
            panic!("expected a default binding")
        };
        assert_eq!(
            library.contract_bounds(helper),
            library.contract_bounds(ValueId(1))
        );
        assert_eq!(evidence.len(), 1);
    }

    #[test]
    fn cyclic_implementation_requirements_are_reported() {
        let module = parse_from_str(
            "type Panel: {} type Canvas: {} panel: Panel
             contract draw: Canvas
             impl<T: draw> T: draw
             painted = draw(panel)",
        )
        .unwrap();
        assert!(matches!(
            check_bindings(&module),
            Err(CheckError::CyclicImplementation { contract, receiver, .. }) if contract == "draw" && receiver == "Panel"
        ));
    }

    #[test]
    fn a_contract_call_can_infer_its_type_arguments_from_a_curried_call() {
        let module = parse_from_str(
            "type Panel: {} type Point: {} type Bool: {}
             panel: Panel point: Point
             contract eq<Rhs>: [Rhs] Bool
             impl Panel: eq<Point>
             compared = eq(panel)(point)",
        )
        .unwrap();
        assert!(check_bindings(&module).is_ok());
    }

    #[test]
    fn a_contract_implementation_must_match_its_declared_result_type() {
        let module = parse_from_str(
            "type Panel: {} type Canvas: {} contract draw: Canvas
             impl Panel: draw = [panel] panel",
        )
        .unwrap();
        assert!(matches!(
            check_bindings(&module),
            Err(CheckError::TypeMismatch { expected, actual, .. })
                if expected == "Canvas" && actual == "Panel"
        ));
    }

    #[test]
    fn duplicate_implementations_are_checked_using_type_identity() {
        let module = parse_from_str(
            "type Panel: {} type A: {} type B: {}
             contract draw<T>: T
             impl Panel: draw<A | B>
             impl (Panel): draw<B | A>",
        )
        .unwrap();
        assert!(matches!(
            check_bindings(&module),
            Err(CheckError::DuplicateImplementation { contract, receiver, .. })
                if contract.as_ref() == "draw" && receiver == "Panel"
        ));
    }

    #[test]
    fn a_union_cannot_have_a_direct_implementation() {
        let module = parse_from_str(
            "type Panel: {} type Label: {} type Canvas: {} contract draw: Canvas
             impl Panel | Label: draw",
        )
        .unwrap();
        assert!(matches!(
            check_bindings(&module),
            Err(CheckError::Resolve(
                ResolveError::UnionImplementation { .. }
            ))
        ));
    }

    #[test]
    fn unloaded_module_declarations_are_reported() {
        let module = parse_from_str("module ui").unwrap();
        assert!(matches!(
            check_bindings(&module),
            Err(CheckError::Resolve(ResolveError::Unsupported {
                construct: "module declarations",
                cursor: Some(_)
            }))
        ));
    }

    #[test]
    fn aliases_share_the_original_type_constructor_tag_and_exports() {
        let module = parse_from_str(
            "@export alias Card = widgets.View
             @export alias widgets = controls
             module controls {
                 @export alias View = Panel
                 @tag type Panel<T> = [@attr(content) value: T] {}
             }
             type A: [] {}
             create = Card<A>
             original = widgets.View<A>
             rendered = <Card content=(A())/>
             accept: [Card<A>] A",
        )
        .unwrap();
        let library = check_bindings(&module).unwrap();
        let exports = library.exports();
        let widgets = exports.module("widgets").unwrap();
        assert_eq!(
            exports.type_id("Card").unwrap(),
            widgets.type_id("View").unwrap()
        );
        assert_eq!(
            exports.value("Card").unwrap(),
            widgets.value("View").unwrap()
        );
        assert_eq!(library.bindings[0].body, library.bindings[1].body);
        let Type::Function { parameters, .. } = library.bindings[3].ty() else {
            panic!()
        };
        assert_eq!(
            parameters.as_slice(),
            std::slice::from_ref(library.bindings[2].ty())
        );
    }

    #[test]
    fn contract_and_value_aliases_keep_implementation_and_binding_identity() {
        let module = parse_from_str(
            "type A: [] {}
             @export contract result: A
             @export alias projected = result
             impl A: projected
             @export id<T> = [x: T] x
             @export alias identity = id
             value = projected(identity(A()))",
        )
        .unwrap();
        let library = check_bindings(&module).unwrap();
        let exports = library.exports();
        assert_eq!(
            exports.contract("projected").unwrap(),
            exports.contract("result").unwrap()
        );
        assert_eq!(
            exports.value("identity").unwrap(),
            exports.value("id").unwrap()
        );
        assert_eq!(library.implementations().len(), 1);
    }

    #[test]
    fn generic_aliases_expand_at_every_reference() {
        let module = parse_from_str(
            "@export module ui {
                @export type A: [] {} @export type B: [] {}
                @tag type Pair<X, Y> = [first: X, second: Y] {}
                @export alias Flip<T,U> = Pair<U,T>
                @export alias Diag<T> = Flip<T,T>
                @export alias Both = Diag
                pair<X,Y> = [x:X,y:Y] Pair<X,Y>(x,y)
                @export alias same<T> = pair<T,T>
                contract project<R>: R
                @export alias extract<T> = project<Pair<T,T>>
                impl A: extract<A>
            }
            first = <ui.Both first=(ui.A()) second=(ui.A())/>
            second = ui.same(ui.A(),ui.A())
            third = ui.extract<ui.A>(ui.A())
            ordered = ui.Flip<ui.A,ui.B>(ui.B(),ui.A())
            annot: ui.Flip<ui.A,ui.B>
            id = ui.same<ui.B>
            alias Concrete = ui.Diag<ui.A>
            concrete: Concrete",
        )
        .unwrap();
        let library = check_bindings(&module).unwrap();
        let get = |name: &str| {
            library
                .bindings
                .iter()
                .find(|b| b.name.as_ref() == name)
                .unwrap()
                .ty()
        };
        assert_eq!(get("first"), get("second"));
        assert_eq!(get("first"), get("third"));
        assert_eq!(get("first"), get("concrete"));
        assert_eq!(get("ordered"), get("annot"));
        assert_ne!(get("ordered"), get("first"));
        let ui = library.exports().module("ui").unwrap();
        assert_eq!(ui.alias("Both").unwrap().parameter_count, 1);
        assert_eq!(ui.alias("Both"), ui.alias("Diag"));
        assert_eq!(ui.fixed_type_arguments("Both"), None);
    }

    #[test]
    fn generic_aliases_check_their_own_bounds_and_the_target_bounds() {
        let prelude = "type A: [] {} type B: [] {} contract c: A impl A: c
            type Box<T: c>: {} id<T> = [x:T] x contract r<T>: A
            @export alias Wrapped<T: c> = Box<T>
            alias allowed<T: c> = id<T> alias req<T: c> = r<T>";
        let module = parse_from_str(&format!(
            "{prelude} x: Wrapped<A> y = allowed(A()) impl A: req<A>"
        ))
        .unwrap();
        let library = check_bindings(&module).unwrap();
        assert_eq!(library.exports().alias("Wrapped").unwrap().bounds.len(), 1);
        for suffix in [
            "alias Missing<T> = Box<T>",
            "alias Lost<T> = Wrapped<T>",
            "x: Wrapped<B>",
            "x = allowed(B())",
            "x = allowed<B>",
            "impl A: req<B>",
            "x = allowed(A(), A())",
        ] {
            let module = parse_from_str(&format!("{prelude} {suffix}")).unwrap();
            assert!(analyze(&module).is_err(), "{suffix}");
        }
    }

    #[test]
    fn generic_alias_uses_validate_arguments_even_when_erased_by_expansion() {
        let prelude = "type A: [] {} type B: [] {} contract c: A impl A: c
            type Box<T: c>: {} a: A alias Constant<T> = A alias constant<T: c> = a";
        for suffix in [
            "box: Constant<Box<B>>",
            "bad = constant<B>",
            "ambiguous = constant",
        ] {
            let module = parse_from_str(&format!("{prelude} {suffix}")).unwrap();
            assert!(analyze(&module).is_err(), "{suffix}");
        }
        let module = parse_from_str(&format!("{prelude} good = constant<A>")).unwrap();
        let library = check_bindings(&module).unwrap();
        assert_eq!(library.bindings[0].ty(), library.bindings[1].ty());
    }

    #[test]
    fn generic_alias_bounds_are_checked_in_the_callers_generic_scope() {
        let prelude =
            "type A: [] {} contract c: A impl A: c id<T> = [x:T] x alias check<T:c> = id<T>";
        let valid = parse_from_str(&format!("{prelude} f<T:c> = [x:T] check(x)")).unwrap();
        check_bindings(&valid).unwrap();
        let invalid = parse_from_str(&format!("{prelude} f<T> = [x:T] check(x)")).unwrap();
        assert!(matches!(
            check_bindings(&invalid),
            Err(CheckError::MissingImplementation { .. })
        ));
    }

    #[test]
    fn fixed_aliases_preserve_types_calls_tags_bounds_and_dispatch() {
        let module = parse_from_str(
            "@export module ui {
                @export alias Cell = Box<Item>
                @export alias echo = id<Item>
                @export alias project = read<Item>
                alias Item = A
                @export type A: [] {}
                @tag type Box<T> = [value: T] {}
                id<T> = [x: T] x
                contract read<R>: R
                impl A: project
                use<T: project> = [x: T] project(x)
             }
             alias Cell = ui.Cell
             box = <Cell value=(ui.echo(ui.A()))/>
             plain = Cell(ui.A())
             take: [Cell] ui.A
             viaContract = ui.project(ui.A())
             fnValue = ui.echo",
        )
        .unwrap();
        let library = check_bindings(&module).unwrap();
        let exported = library.exports().module("ui").unwrap();
        let a = Type::Named {
            target: TypeTarget::Declaration(exported.type_id("A").unwrap()),
            arguments: vec![],
        };
        for alias in ["Cell", "echo", "project"] {
            assert_eq!(
                exported.fixed_type_arguments(alias),
                Some(std::slice::from_ref(&a))
            );
        }
        let get = |name: &str| {
            library
                .bindings
                .iter()
                .find(|binding| binding.name.as_ref() == name)
                .unwrap()
                .ty()
        };
        assert_eq!(get("box"), get("plain"));
        assert_eq!(get("viaContract"), &a);
        assert_eq!(
            get("fnValue"),
            &Type::Function {
                parameters: vec![a.clone()],
                result: Box::new(a)
            }
        );
    }

    #[test]
    fn a_specialized_tag_function_uses_fixed_arguments_for_its_defaults() {
        let module = parse_from_str(
            "type Width: [] {}
             @tag label<T>: [@attr(first) @default(= second) T, @attr(second) T] T
             alias widthLabel = label<Width>
             value = <widthLabel second=(Width())/>",
        )
        .unwrap();
        let library = check_bindings(&module).unwrap();
        let BindingBody::Definition(value) = &library.bindings[1].body else {
            panic!()
        };
        let ExprKind::Body { result, bindings } = &value.kind else {
            panic!()
        };
        for call in [&bindings[0].expr, result.as_ref()] {
            let ExprKind::Call { type_arguments, .. } = &call.kind else {
                panic!()
            };
            assert_eq!(type_arguments, std::slice::from_ref(&value.ty));
        }
    }

    #[test]
    fn fixed_aliases_check_arity_and_bounds_even_when_unused() {
        for source in [
            "type A: {} type Pair<X,Y>: {} alias Bad = Pair<A>",
            "type A: {} id<T> = [x: T] x alias Bad = id<A,A>",
            "type A: {} contract eq<R>: A alias Bad = eq<A,A>",
            "type A: {} contract c: A type Box<T: c>: {} alias Bad = Box<A>",
            "type A: {} contract c: A id<T: c> = [x: T] x alias Bad = id<A>",
            "type A: {} contract c: A contract eq<T: c>: A alias Bad = eq<A>",
            "type A: {} type Box<T>: {} alias Fixed = Box<A> bad: Fixed<A>",
            "type A: {} id<T> = [x: T] x alias fixed = id<A> bad = fixed<A>",
            "type A: {} type Box<T>: {} alias Bad = Box<_>",
            "type A: {} type B: [] {} id<T> = [x: T] x alias onlyA = id<A> bad = onlyA(B())",
            "type A: [] {} contract c<T>: A alias cA = c<A> impl A: cA impl A: c<A>",
        ] {
            let module = parse_from_str(source).unwrap();
            assert!(analyze(&module).is_err(), "{source}");
        }
    }

    #[test]
    fn invalid_alias_targets_and_cycles_are_diagnosed_without_a_use() {
        for (source, message) in [
            ("alias a = b alias b = a", "cyclic alias"),
            ("alias a = missing", "unknown alias target"),
            (
                "alias a = ui.secret module ui { type secret: {} }",
                "is private",
            ),
            ("type A: {} alias A = A", "already declared"),
        ] {
            let module = parse_from_str(source).unwrap();
            assert!(
                check_bindings(&module)
                    .unwrap_err()
                    .to_string()
                    .contains(message),
                "{source}"
            );
        }
    }

    #[test]
    fn a_missing_tag_target_is_reported_before_its_arguments() {
        let source = "panel = <Panel width=(missing)/>";
        let module = parse_from_str(source).unwrap();
        assert_eq!(
            check_bindings(&module),
            Err(CheckError::Resolve(ResolveError::UnknownValue {
                name: "Panel".into(),
                cursor: Some(Cursor::default().advanced("panel = <".chars())),
            })),
        );
    }

    fn literal_scope<'a>(
        expr: &'a TypedExpr,
        ty: &Type,
        expected_text: &str,
    ) -> &'a crate::semantics::LiteralScope {
        let ExprKind::ParseLiteral { text, scope } = &expr.kind else {
            panic!("expected a typed literal");
        };
        assert_eq!((&expr.ty, text.as_ref()), (ty, expected_text));
        scope
    }

    #[test]
    fn typed_literals_use_the_same_parser_in_tags_calls_and_ascriptions() {
        let module = parse_from_str(
            r#"@parse type Width: {}
               @tag label: [@attr(width) Width] Width
               tag = <label width="12\npx"/>
               call = label("12\npx")
               explicit = "12\npx": Width"#,
        )
        .unwrap();
        let library = check_bindings(&module).unwrap();
        assert!(
            library
                .type_declaration(TypeId(0))
                .unwrap()
                .has_literal_parser
        );
        let Type::Function { parameters, .. } = library.bindings[0].ty() else {
            panic!("expected a function declaration");
        };
        for binding in &library.bindings[1..3] {
            let BindingBody::Definition(TypedExpr {
                kind: ExprKind::Call { arguments, .. },
                ..
            }) = &binding.body
            else {
                panic!("expected a function call");
            };
            let [literal] = arguments.as_slice() else {
                panic!("expected one argument");
            };
            literal_scope(literal, &parameters[0], "12\npx");
        }
        let BindingBody::Definition(TypedExpr {
            ty,
            kind: ExprKind::Ascribed(literal),
        }) = &library.bindings[3].body
        else {
            panic!("expected a type ascription");
        };
        assert_eq!(ty, &parameters[0]);
        literal_scope(literal, ty, "12\npx");
    }

    #[test]
    fn a_tag_literal_can_use_a_type_inferred_from_another_argument() {
        let module = parse_from_str(
            r#"@parse type Width: {}
               width: Width
               @tag type Panel<T> = [literal: T, witness: T] {}
               panel = <Panel literal="12px" witness=(width)/>"#,
        )
        .unwrap();
        let library = check_bindings(&module).unwrap();
        let BindingBody::Definition(TypedExpr {
            kind: ExprKind::Call { arguments, .. },
            ..
        }) = &library.bindings[1].body
        else {
            panic!("expected a constructor call");
        };
        literal_scope(&arguments[0], library.bindings[0].ty(), "12px");
    }

    #[test]
    fn a_tag_literal_can_use_a_type_inferred_from_the_result() {
        let module = parse_from_str(
            r#"@parse type Width: {}
               @tag label<T>: [@attr(value) T] T
               from_tag = <label value="12px"/>: Width"#,
        )
        .unwrap();
        let library = check_bindings(&module).unwrap();
        let BindingBody::Definition(TypedExpr {
            kind: ExprKind::Ascribed(result),
            ty,
        }) = &library.bindings[1].body
        else {
            panic!("expected a typed result");
        };
        let ExprKind::Call {
            type_arguments,
            arguments,
            ..
        } = &result.kind
        else {
            panic!("expected a tag function call");
        };
        assert_eq!(type_arguments, std::slice::from_ref(ty));
        let [literal] = arguments.as_slice() else {
            panic!("expected one argument");
        };
        literal_scope(literal, ty, "12px");
    }

    #[test]
    fn literal_scopes_preserve_shadowing_aliases_and_forward_bindings() {
        let module = parse_from_str(
            r#"@parse type Width: {}
               w: Width
               alias other = w
               root = "{w}": Width
               nested = [w: Width] (read) {
                   read = "{later}": Width
                   later = w
               }"#,
        )
        .unwrap();
        let library = check_bindings(&module).unwrap();
        let width = library.bindings[0].ty();
        let BindingBody::Definition(TypedExpr {
            kind: ExprKind::Ascribed(literal),
            ..
        }) = &library.bindings[1].body
        else {
            panic!("expected a module-level literal");
        };
        let root = literal_scope(literal, width, "{w}");
        assert_eq!(root.binding("w"), Some(ValueId(0)));
        assert_eq!(root.binding("later"), None);

        let BindingBody::Definition(TypedExpr {
            kind: ExprKind::Lambda { parameters, body },
            ..
        }) = &library.bindings[2].body
        else {
            panic!("expected a lambda");
        };
        let ExprKind::Body { bindings, .. } = &body.kind else {
            panic!("expected auxiliary bindings");
        };
        let ExprKind::Ascribed(literal) = &bindings[0].expr.kind else {
            panic!("expected a literal in the first auxiliary binding");
        };
        let local = literal_scope(literal, width, "{later}");
        assert_eq!(local.binding("later"), Some(bindings[1].id));
        assert_eq!(local.binding("w"), Some(parameters[0]));
        assert_eq!(local.binding("other"), Some(ValueId(0)));
    }

    #[test]
    fn a_literal_needs_a_type_with_a_declared_parser() {
        let unknown = parse_from_str(r#"@parse type Width: {} bare = "12px""#).unwrap();
        assert!(matches!(
            check_bindings(&unknown),
            Err(CheckError::CannotInferLiteralType { .. })
        ));

        let missing = parse_from_str(
            r#"type Width: {} @tag type Panel = [width: Width] {}
               panel = <Panel width="12px"/>"#,
        )
        .unwrap();
        assert!(matches!(
            check_bindings(&missing),
            Err(CheckError::LiteralParserRequired { ty, .. }) if ty == "Width"
        ));
    }

    #[test]
    fn parse_is_a_marker_on_the_type_declaration() {
        for (source, expected) in [
            (
                "@parse(width) type Width: {}",
                "@parse does not take an argument",
            ),
            ("@parse @parse type Width: {}", "duplicate @parse attribute"),
        ] {
            let module = parse_from_str(source).unwrap();
            assert!(matches!(
                check_bindings(&module),
                Err(CheckError::Resolve(ResolveError::InvalidParse { message, cursor: Some(_) }))
                    if message == expected
            ));
        }
    }

    #[test]
    fn a_tag_checks_named_arguments_as_a_generic_constructor_call() {
        let module = parse_from_str(
            "type Width: {} type Height: {}
             @tag type Panel<T> = [width: T, height: Height] {}
             width: Width height: Height
             panel = <Panel height=(height) width=(width)/>",
        )
        .unwrap();
        let library = check_bindings(&module).unwrap();
        let named = |id| Type::Named {
            target: TypeTarget::Declaration(TypeId(id)),
            arguments: vec![],
        };
        let width = named(0);
        let height = named(1);
        let panel = Type::Named {
            target: TypeTarget::Declaration(TypeId(2)),
            arguments: vec![width.clone()],
        };
        let reference = |id, ty| TypedExpr {
            ty,
            kind: ExprKind::Reference(ValueId(id)),
        };
        assert_eq!(
            library.bindings[2].body,
            BindingBody::Definition(TypedExpr {
                ty: panel.clone(),
                kind: ExprKind::Call {
                    callee: Box::new(TypedExpr {
                        ty: Type::Function {
                            parameters: vec![width.clone(), height.clone()],
                            result: Box::new(panel),
                        },
                        kind: ExprKind::Constructor(TypeId(2)),
                    }),
                    type_arguments: vec![width.clone()],
                    arguments: vec![reference(0, width), reference(1, height)],
                },
            })
        );
    }

    #[test]
    fn an_expected_type_specializes_a_tag_without_arguments() {
        let module = parse_from_str(
            "type Width: {} @tag type Panel<T>: [] {} panel = (<Panel/>): Panel<Width>",
        )
        .unwrap();
        let library = check_bindings(&module).unwrap();
        assert_eq!(
            library.bindings[0].ty(),
            &Type::Named {
                target: TypeTarget::Declaration(TypeId(1)),
                arguments: vec![Type::Named {
                    target: TypeTarget::Declaration(TypeId(0)),
                    arguments: vec![],
                }],
            }
        );
    }

    #[test]
    fn a_tag_argument_alias_preserves_the_constructor_parameter_name() {
        let module = parse_from_str(
            "type Width: {} w: Width
             @tag type Panel = [@attr(width) size: Width, @default(= size) height: Width] { value = size }
             panel = <Panel width=(w)/>
             result = panel.value",
        )
        .unwrap();
        let library = check_bindings(&module).unwrap();
        let definition = library.type_definition(TypeId(1)).unwrap();
        assert_eq!(
            definition.bindings[0].expr.kind,
            ExprKind::Reference(definition.parameters[0].0)
        );
        assert_eq!(library.bindings[2].ty(), library.bindings[0].ty());
    }

    #[test]
    fn a_tagged_lambda_is_called_with_inferred_type_arguments() {
        let module = parse_from_str(
            "type Text: {} value: Text
             from_tag = <label text=(value)/>
             from_call = label(value)
             @tag label<T> = [@attr(text) content: T] content",
        )
        .unwrap();
        let library = check_bindings(&module).unwrap();
        let expected = library.bindings[0].ty();
        assert_eq!(library.bindings[1].ty(), expected);
        let BindingBody::Definition(tag) = &library.bindings[1].body else {
            panic!("expected a binding definition");
        };
        let ExprKind::Call {
            callee,
            type_arguments,
            arguments,
        } = &tag.kind
        else {
            panic!("expected a function call");
        };
        assert_eq!(callee.kind, ExprKind::Reference(ValueId(3)));
        assert_eq!(type_arguments, std::slice::from_ref(expected));
        assert_eq!(arguments[0].kind, ExprKind::Reference(ValueId(0)));
    }

    #[test]
    fn a_tagged_lambda_default_can_reference_a_later_parameter() {
        let module = parse_from_str(
            "type Text: {} value: Text
             @tag label<T> = [@default(= content) prefix: T, @attr(text) content: T] prefix
             result = <label text=(value)/>",
        )
        .unwrap();
        let library = check_bindings(&module).unwrap();
        let BindingBody::Definition(result) = &library.bindings[2].body else {
            panic!("expected a binding definition");
        };
        assert_eq!(result.ty, *library.bindings[0].ty());
        let ExprKind::Body { bindings, result } = &result.kind else {
            panic!("expected a body with argument bindings");
        };
        let ExprKind::Call { arguments, .. } = &result.kind else {
            panic!("expected a call to the tag function");
        };
        assert_eq!(arguments.len(), 2);
        assert_eq!(arguments[0].kind, ExprKind::Reference(bindings[0].id));
        let ExprKind::Call { arguments, .. } = &bindings[0].expr.kind else {
            panic!("expected a call to the default expression");
        };
        assert_eq!(arguments[0].kind, ExprKind::Reference(bindings[1].id));
    }

    #[test]
    fn a_tagged_function_declaration_can_collect_children_and_named_arguments() {
        let module = parse_from_str(
            "type Leaf: {} leaf: Leaf
             @tag row<T>: [@attr(first) T, @children *T] *T
             value = <row first=(leaf)>(leaf)</row>",
        )
        .unwrap();
        let library = check_bindings(&module).unwrap();
        let BindingBody::Definition(value) = &library.bindings[2].body else {
            panic!("expected a binding definition");
        };
        let ExprKind::Call {
            callee, arguments, ..
        } = &value.kind
        else {
            panic!("expected a function call");
        };
        assert_eq!(callee.kind, ExprKind::Reference(ValueId(1)));
        assert_eq!(arguments[0].kind, ExprKind::Reference(ValueId(0)));
        assert!(matches!(&arguments[1].kind, ExprKind::Array(items) if items.len() == 1));
        assert_eq!(
            value.ty,
            Type::Array(Box::new(library.bindings[0].ty().clone()))
        );
    }

    #[test]
    fn tag_function_attributes_require_a_callable_with_named_tag_arguments() {
        for (source, expected) in [
            (
                "type Leaf: {} @tag leaf: Leaf",
                "@tag requires a function type declaration or a lambda definition",
            ),
            (
                "type Leaf: {} @tag leaf: [Leaf] Leaf",
                "an unnamed tag parameter requires @attr(name) or @children",
            ),
            (
                "type Leaf: {} leaf = [x: Leaf] x result = <leaf x=(value)/>",
                "\"leaf\" has no @tag attribute",
            ),
        ] {
            let module = parse_from_str(source).unwrap();
            assert!(
                matches!(check_bindings(&module), Err(CheckError::Resolve(ResolveError::InvalidTag { message, cursor: Some(_) })) if message == expected)
            );
        }
    }

    #[test]
    fn tag_children_are_an_array_and_infer_the_constructor_type_arguments() {
        let module = parse_from_str(
            "@tag type Leaf = [] {} leaf: Leaf
             @tag type Row<T> = [@children items: *T] {}
             row = <Row><Leaf/>(leaf)</Row>",
        )
        .unwrap();
        let library = check_bindings(&module).unwrap();
        let leaf = library.bindings[0].ty();
        let BindingBody::Definition(row) = &library.bindings[1].body else {
            panic!("expected a binding definition");
        };
        let ExprKind::Call {
            type_arguments,
            arguments,
            ..
        } = &row.kind
        else {
            panic!("expected a constructor call");
        };
        assert_eq!(type_arguments, std::slice::from_ref(leaf));
        assert_eq!(arguments[0].ty, Type::Array(Box::new(leaf.clone())));
        let ExprKind::Array(items) = &arguments[0].kind else {
            panic!("expected a child array");
        };
        assert!(
            matches!(&items[0].kind, ExprKind::Call { callee, .. } if callee.kind == ExprKind::Constructor(TypeId(0)))
        );
        assert_eq!(items[1].kind, ExprKind::Reference(ValueId(0)));
    }

    #[test]
    fn both_empty_tag_forms_supply_an_empty_array() {
        let module = parse_from_str(
            "type Leaf: {}
             @tag type Row<T> = [@children items: *T] {}
             paired = (<Row></Row>): Row<Leaf>
             short = (<Row/>): Row<Leaf>",
        )
        .unwrap();
        let library = check_bindings(&module).unwrap();
        for binding in &library.bindings {
            let BindingBody::Definition(expr) = &binding.body else {
                panic!("expected a binding definition");
            };
            let ExprKind::Ascribed(row) = &expr.kind else {
                panic!("expected a type ascription");
            };
            let ExprKind::Call { arguments, .. } = &row.kind else {
                panic!("expected a constructor call");
            };
            assert_eq!(arguments[0].kind, ExprKind::Array(vec![]));
            assert_eq!(
                arguments[0].ty,
                Type::Array(Box::new(Type::Named {
                    target: TypeTarget::Declaration(TypeId(0)),
                    arguments: vec![]
                }))
            );
        }
    }

    #[test]
    fn a_single_child_is_passed_directly() {
        let module = parse_from_str(
            "type Leaf: {} type Other: {} leaf: Leaf
             @tag type Panel = [@children item: (Leaf | Other)] {}
             panel = <Panel>(leaf)</Panel>",
        )
        .unwrap();
        let library = check_bindings(&module).unwrap();
        let BindingBody::Definition(panel) = &library.bindings[1].body else {
            panic!("expected a binding definition");
        };
        let ExprKind::Call { arguments, .. } = &panel.kind else {
            panic!("expected a constructor call");
        };
        assert_eq!(
            arguments,
            &[TypedExpr {
                ty: library.bindings[0].ty().clone(),
                kind: ExprKind::Reference(ValueId(0)),
            }]
        );
    }

    #[test]
    fn an_omitted_single_child_can_use_a_default() {
        let module = parse_from_str(
            "type Leaf: {} leaf: Leaf
             @tag type Panel = [@children @default(= leaf) item: Leaf] {}
             panel = <Panel/>",
        )
        .unwrap();
        let library = check_bindings(&module).unwrap();
        let BindingBody::Definition(panel) = &library.bindings[1].body else {
            panic!("expected a binding definition");
        };
        assert!(
            matches!(&panel.kind, ExprKind::Body { result, bindings } if bindings.len() == 1 && matches!(result.kind, ExprKind::Call { .. }))
        );
    }

    #[test]
    fn a_single_child_parameter_reports_an_incorrect_child_count() {
        for (tag, count) in [("<Panel/>", 0), ("<Panel>(leaf)(leaf)</Panel>", 2)] {
            let source = format!(
                "type Leaf: {{}} leaf: Leaf @tag type Panel = [@children item: Leaf] {{}} panel = {tag}"
            );
            let module = parse_from_str(&source).unwrap();
            let expected = format!("tag \"Panel\" expects one child, found {count}");
            assert!(
                matches!(check_bindings(&module), Err(CheckError::Resolve(ResolveError::InvalidTag { message, .. })) if message == expected)
            );
        }
    }

    #[test]
    fn the_child_annotation_determines_the_argument_shape() {
        let module = parse_from_str(
            "type Leaf: {} leaf: Leaf
             @tag type Panel<T> = [@children item: T] {}
             @tag type Row<T> = [@children items: (*T)] {}
             panel = <Panel>(leaf)</Panel>
             row = <Row>(leaf)</Row>",
        )
        .unwrap();
        let library = check_bindings(&module).unwrap();
        let leaf = library.bindings[0].ty();
        assert_eq!(
            library.bindings[1].ty(),
            &Type::Named {
                target: TypeTarget::Declaration(TypeId(1)),
                arguments: vec![leaf.clone()]
            }
        );
        assert_eq!(
            library.bindings[2].ty(),
            &Type::Named {
                target: TypeTarget::Declaration(TypeId(2)),
                arguments: vec![leaf.clone()]
            }
        );
    }

    #[test]
    fn substituting_an_array_for_a_type_parameter_keeps_a_single_child() {
        let module = parse_from_str(
            "type Leaf: {} leaves: *Leaf
             @tag type Panel<T> = [@children items: T] {}
             panel = <Panel>(leaves)</Panel>",
        )
        .unwrap();
        let library = check_bindings(&module).unwrap();
        let BindingBody::Definition(panel) = &library.bindings[1].body else {
            panic!("expected a binding definition");
        };
        let ExprKind::Call { arguments, .. } = &panel.kind else {
            panic!("expected a constructor call");
        };
        assert_eq!(
            arguments,
            &[TypedExpr {
                ty: library.bindings[0].ty().clone(),
                kind: ExprKind::Reference(ValueId(0))
            }]
        );
    }

    #[test]
    fn a_child_with_the_wrong_type_reports_a_type_mismatch() {
        let module = parse_from_str(
            "type Leaf: {} type Other: {} other: Other
             @tag type Row = [@children items: *Leaf] {}
             row = <Row>(other)</Row>",
        )
        .unwrap();
        assert!(
            matches!(check_bindings(&module), Err(CheckError::TypeMismatch { expected, actual, .. }) if expected == "Leaf" && actual == "Other")
        );
    }

    #[test]
    fn a_default_can_reference_the_child_array() {
        let module = parse_from_str(
            "type Leaf: {} leaf: Leaf
             @tag type Row<T> = [@default(= items) saved: *T, @children items: *T] { mirror = saved }
             row = <Row>(leaf)</Row>
             mirror = row.mirror",
        )
        .unwrap();
        let library = check_bindings(&module).unwrap();
        assert_eq!(
            library.bindings[2].ty(),
            &Type::Array(Box::new(library.bindings[0].ty().clone()))
        );
    }

    #[test]
    fn children_have_one_tag_parameter_and_no_named_argument() {
        for (parameters, tag, expected) in [
            (
                "",
                "<Row>(leaf)</Row>",
                "tag \"Row\" does not accept children",
            ),
            (
                "@children items: *Leaf",
                "<Row items=(leaf)/>",
                "unknown tag argument \"items\"",
            ),
            (
                "@children first: *Leaf, @children second: *Leaf",
                "<Row/>",
                "a tag can have only one child parameter",
            ),
            (
                "@children first: Leaf, @children second: *Leaf",
                "<Row/>",
                "a tag can have only one child parameter",
            ),
            (
                "@children @children items: *Leaf",
                "<Row/>",
                "duplicate @children attribute",
            ),
            (
                "@children items",
                "<Row/>",
                "@children requires a type annotation",
            ),
            (
                "@children(items) items: *Leaf",
                "<Row/>",
                "@children does not take an argument",
            ),
            (
                "@attr(items) @children items: *Leaf",
                "<Row/>",
                "@attr cannot name a @children parameter",
            ),
        ] {
            let source = format!(
                "type Leaf: {{}} leaf: Leaf @tag type Row = [{parameters}] {{}} row = {tag}"
            );
            let module = parse_from_str(&source).unwrap();
            assert!(
                matches!(check_bindings(&module), Err(CheckError::Resolve(ResolveError::InvalidTag { message, .. })) if message == expected),
                "{source}"
            );
        }
    }

    #[test]
    fn a_tag_uses_the_public_argument_name_in_diagnostics() {
        for (tag, expected) in [
            ("<Panel/>", "missing tag argument \"width\""),
            ("<Panel size=(w)/>", "unknown tag argument \"size\""),
            (
                "<Panel width=(w) width=(w)/>",
                "duplicate tag argument \"width\"",
            ),
        ] {
            let source = format!(
                "type Width: {{}} w: Width @tag type Panel = [@attr(width) size: Width] {{}} panel = {tag}"
            );
            let module = parse_from_str(&source).unwrap();
            assert!(
                matches!(check_bindings(&module), Err(CheckError::Resolve(ResolveError::InvalidTag { message, .. })) if message == expected),
                "{source}"
            );
        }
    }

    #[test]
    fn invalid_tag_argument_aliases_are_reported_once() {
        for (parameters, expected) in [
            (
                "@attr(\"width\") size: Width",
                "@attr requires a tag argument name written as @attr(name)",
            ),
            (
                "@attr(width) @attr(height) size: Width",
                "duplicate @attr attribute",
            ),
            (
                "@attr(width) size: Width, width: Width",
                "duplicate tag parameter name \"width\"",
            ),
            (
                "@attr(width) size: Width, @attr(width) other: Width",
                "duplicate tag parameter name \"width\"",
            ),
        ] {
            let source = format!(
                "type Width: {{}} @tag type Panel = [{parameters}] {{}} first = <Panel/> second = <Panel/>"
            );
            let module = parse_from_str(&source).unwrap();
            let errors = analyze(&module).unwrap_err();
            assert!(
                matches!(errors.as_slice(), [CheckError::Resolve(ResolveError::InvalidTag { message, cursor: Some(_) })] if message == expected),
                "{source}: {errors:?}"
            );
        }
    }

    #[test]
    fn tag_default_closes_over_its_defining_body() {
        let module = parse_from_str(
            "type A: {} type B: {} a: A b: B
             @tag label = ([@default(= local) x: A] x) { local = a }
             value = (<label/>) { local = b }",
        )
        .unwrap();
        let library = check_bindings(&module).unwrap();
        let body = |id| {
            let BindingBody::Definition(expr) = &library.binding(id).unwrap().body else {
                panic!()
            };
            let ExprKind::Body { result, bindings } = &expr.kind else {
                panic!()
            };
            (result, bindings)
        };
        let (_, defining_scope) = body(ValueId(2));
        let (tag_call, caller_scope) = body(ValueId(3));
        let ExprKind::Body { bindings, .. } = &tag_call.kind else {
            panic!()
        };
        let ExprKind::Call {
            callee, arguments, ..
        } = &bindings[0].expr.kind
        else {
            panic!()
        };
        assert!(arguments.is_empty());
        let ExprKind::Reference(helper) = callee.kind else {
            panic!()
        };
        let (lambda, captured_scope) = body(helper);
        assert!(std::sync::Arc::ptr_eq(captured_scope, defining_scope));
        assert_ne!(captured_scope[0].id, caller_scope[0].id);
        let ExprKind::Lambda { body, .. } = &lambda.kind else {
            panic!()
        };
        assert_eq!(body.kind, ExprKind::Reference(defining_scope[0].id));
    }

    #[test]
    fn declared_constructor_tag_lowers_attributes_children_and_defaults() {
        let module = parse_from_str(
            "type A: {} a: A
             module ui {
                @export @tag type Row<T>: [
                    @attr(first) @default(= second) T, @attr(second) T, @children *T
                ] {}
             }
             row = <ui.Row second=(a)>(a)(a)</ui.Row>
             explicit = <ui.Row second=(a) first=(a)/>",
        )
        .unwrap();
        let library = check_bindings(&module).unwrap();
        let BindingBody::Definition(row) = &library.bindings[1].body else {
            panic!()
        };
        let ExprKind::Body { bindings, result } = &row.kind else {
            panic!()
        };
        let ExprKind::Call {
            callee,
            arguments,
            type_arguments,
        } = &result.kind
        else {
            panic!()
        };
        assert_eq!(callee.kind, ExprKind::Constructor(TypeId(1)));
        assert_eq!(
            type_arguments,
            std::slice::from_ref(library.bindings[0].ty())
        );
        assert_eq!(arguments.len(), 3);
        for (argument, binding) in arguments.iter().zip(bindings.iter()) {
            assert_eq!(argument.kind, ExprKind::Reference(binding.id));
        }
        let ExprKind::Call {
            callee, arguments, ..
        } = &bindings[0].expr.kind
        else {
            panic!()
        };
        assert_eq!(arguments[0].kind, ExprKind::Reference(bindings[1].id));
        let ExprKind::Reference(helper) = callee.kind else {
            panic!()
        };
        assert!(
            matches!(&library.binding(helper).unwrap().body, BindingBody::Definition(TypedExpr {kind: ExprKind::Lambda { parameters, body }, ..}) if body.kind == ExprKind::Reference(parameters[0]))
        );
        assert!(matches!(&bindings[2].expr.kind, ExprKind::Array(children) if children.len() == 2));
        assert!(
            matches!(&library.bindings[2].body, BindingBody::Definition(TypedExpr { kind: ExprKind::Call { arguments, .. }, .. }) if matches!(&arguments[2].kind, ExprKind::Array(children) if children.is_empty()))
        );
    }

    #[test]
    fn declared_constructor_defaults_are_checked_in_the_type_module() {
        let module = parse_from_str(
            "module ui {
                type A: {} type B: {} outer: B
                @tag type Panel: [@attr(x) @default(= outer) A] {}
             }",
        )
        .unwrap();
        assert!(matches!(
            check_bindings(&module),
            Err(CheckError::TypeMismatch { .. })
        ));
    }

    #[test]
    fn declared_tag_default_uses_a_later_named_parameter() {
        let module = parse_from_str(
            "type A: {} a: A
             @tag tag<T>: [@attr(first) @default(= second) T, @attr(second) T] T
             omitted = <tag second=(a)/>
             supplied = <tag first=(a) second=(a)/>",
        )
        .unwrap();
        let library = check_bindings(&module).unwrap();
        let BindingBody::Definition(omitted) = &library.bindings[2].body else {
            panic!()
        };
        let ExprKind::Body { bindings, .. } = &omitted.kind else {
            panic!()
        };
        let ExprKind::Call {
            callee,
            arguments,
            type_arguments,
        } = &bindings[0].expr.kind
        else {
            panic!()
        };
        assert_eq!(
            type_arguments,
            std::slice::from_ref(library.bindings[0].ty())
        );
        assert_eq!(arguments[0].kind, ExprKind::Reference(bindings[1].id));
        let ExprKind::Reference(helper) = callee.kind else {
            panic!()
        };
        let BindingBody::Definition(default) = &library.binding(helper).unwrap().body else {
            panic!()
        };
        let ExprKind::Lambda { parameters, body } = &default.kind else {
            panic!()
        };
        assert_eq!(body.kind, ExprKind::Reference(parameters[0]));
        assert!(
            matches!(&library.bindings[3].body, BindingBody::Definition(TypedExpr {kind: ExprKind::Call { arguments, .. }, ..}) if arguments.len() == 2)
        );
    }

    #[test]
    fn invalid_declared_tag_default_is_checked_without_a_tag_call() {
        let module =
            parse_from_str("type A: {} type B: {} b: B @tag tag: [@attr(x) @default(= b) A] A")
                .unwrap();
        assert!(matches!(
            check_bindings(&module),
            Err(CheckError::TypeMismatch { .. })
        ));
    }

    #[test]
    fn omitted_tag_arguments_use_defaults_in_constructor_order() {
        let module = parse_from_str(
            "type Width: {}
             @tag type Panel<T> = [first: T, @default(= first) second: T, @default(= second) third: T] {}
             width: Width
             omitted = <Panel first=(width)/>
             overridden = <Panel third=(width) first=(width) second=(width) />",
        )
        .unwrap();
        let library = check_bindings(&module).unwrap();
        let definition = library.type_definition(TypeId(1)).unwrap();
        let BindingBody::Definition(omitted) = &library.bindings[1].body else {
            panic!("expected a binding definition");
        };
        let ExprKind::Body { result, bindings } = &omitted.kind else {
            panic!("expected temporary bindings for constructor arguments");
        };
        let width = library.bindings[0].ty();
        let reference = |id| TypedExpr {
            kind: ExprKind::Reference(id),
            ty: width.clone(),
        };
        assert_eq!(bindings[0].expr, reference(ValueId(0)));
        for index in 1..bindings.len() {
            let ExprKind::Call {
                callee,
                type_arguments,
                arguments,
            } = &bindings[index].expr.kind
            else {
                panic!("expected a call to the default");
            };
            let ExprKind::Reference(helper) = callee.kind else {
                panic!("expected a reference to a generated binding");
            };
            assert_eq!(type_arguments, std::slice::from_ref(width));
            assert_eq!(arguments, &[reference(bindings[index - 1].id)]);
            let BindingBody::Definition(lambda) = &library.binding(helper).unwrap().body else {
                panic!("expected a default binding");
            };
            let ExprKind::Lambda { parameters, body } = &lambda.kind else {
                panic!("expected a default function");
            };
            let preceding = definition.parameters[index - 1].0;
            assert_eq!(parameters, &[preceding]);
            assert_eq!(body.kind, ExprKind::Reference(preceding));
        }
        let ExprKind::Call {
            callee,
            type_arguments,
            arguments,
        } = &result.kind
        else {
            panic!("expected a constructor call");
        };
        assert_eq!(callee.kind, ExprKind::Constructor(TypeId(1)));
        assert_eq!(type_arguments, std::slice::from_ref(width));
        assert_eq!(
            *arguments,
            bindings
                .iter()
                .map(|binding| reference(binding.id))
                .collect::<Vec<_>>()
        );
        let BindingBody::Definition(overridden) = &library.bindings[2].body else {
            panic!("expected a binding definition");
        };
        assert!(
            matches!(&overridden.kind, ExprKind::Call { arguments, .. } if arguments.len() == 3)
        );
        assert_eq!(overridden.ty, omitted.ty);
    }

    #[test]
    fn a_recursive_default_lowers_to_a_call_to_its_own_binding() {
        let module =
            parse_from_str("@tag type Node = [@default(= <Node/>) next: Node] {} value = <Node/>")
                .unwrap();
        let library = check_bindings(&module).unwrap();
        let helper = |expr: &TypedExpr| {
            let ExprKind::Body { bindings, .. } = &expr.kind else {
                panic!("expected a lowered tag call");
            };
            let ExprKind::Call { callee, .. } = &bindings[0].expr.kind else {
                panic!("expected a default call");
            };
            let ExprKind::Reference(helper) = callee.kind else {
                panic!("expected a reference to the default");
            };
            helper
        };
        let BindingBody::Definition(value) = &library.bindings[0].body else {
            panic!("expected a binding definition");
        };
        let default = helper(value);
        let BindingBody::Definition(lambda) = &library.binding(default).unwrap().body else {
            panic!("expected a default binding");
        };
        let ExprKind::Lambda { body, .. } = &lambda.kind else {
            panic!("expected a default function");
        };
        assert_eq!(helper(body), default);
    }

    #[test]
    fn a_default_can_infer_its_type_from_a_later_parameter() {
        let module = parse_from_str(
            "type Width: {} width: Width
             @tag type Panel = [@default(= second) first, second: Width] {}
             panel = <Panel second=(width)/>",
        )
        .unwrap();
        let library = check_bindings(&module).unwrap();
        let definition = library.type_definition(TypeId(1)).unwrap();
        let width = library.bindings[0].ty();
        assert_eq!(&definition.parameters[0].1, width);
        let BindingBody::Definition(panel) = &library.bindings[1].body else {
            panic!("expected a binding definition");
        };
        let ExprKind::Body { bindings, .. } = &panel.kind else {
            panic!("expected temporary bindings");
        };
        let ExprKind::Call { arguments, .. } = &bindings[0].expr.kind else {
            panic!("expected a call to the default");
        };
        assert_eq!(
            arguments,
            &[TypedExpr {
                ty: width.clone(),
                kind: ExprKind::Reference(bindings[1].id)
            }]
        );
    }

    #[test]
    fn circular_defaults_with_known_types_are_ordinary_binding_references() {
        let module = parse_from_str(
            "type Width: {} width: Width
             @tag type Panel = [@default(= second) first: Width, @default(= first) second: Width] {}
             cyclic = <Panel/>
             supplied = <Panel second=(width)/>",
        )
        .unwrap();
        let library = check_bindings(&module).unwrap();
        let body = |index: usize| {
            let BindingBody::Definition(expr) = &library.bindings[index].body else {
                panic!("expected a binding definition");
            };
            let ExprKind::Body { bindings, .. } = &expr.kind else {
                panic!("expected ordinary local bindings");
            };
            bindings
        };
        let cyclic = body(1);
        for (binding, referenced) in cyclic.iter().zip(cyclic.iter().rev()) {
            let ExprKind::Call { arguments, .. } = &binding.expr.kind else {
                panic!("expected a default call");
            };
            assert_eq!(arguments[0].kind, ExprKind::Reference(referenced.id));
        }
        assert_eq!(body(2)[1].expr.kind, ExprKind::Reference(ValueId(0)));
    }

    #[test]
    fn circular_defaults_without_known_types_fail_to_infer_a_parameter() {
        let module = parse_from_str("@tag type Panel = [@default(= second) first, @default(= first) second] {} panel = <Panel/>").unwrap();
        assert!(matches!(
            check_bindings(&module),
            Err(CheckError::CannotInferParameter { .. })
        ));
    }

    #[test]
    fn a_supplied_argument_after_a_default_constrains_its_own_parameter() {
        let module = parse_from_str(
            "type Height: {} type Width: {}
             height: Height width: Width
             @tag type Panel<T> = [@default(= height) h: Height, w: T] {}
             panel = <Panel w=(width)/>",
        )
        .unwrap();
        let library = check_bindings(&module).unwrap();
        let BindingBody::Definition(panel) = &library.bindings[2].body else {
            panic!("expected a binding definition");
        };
        let ExprKind::Body { result, bindings } = &panel.kind else {
            panic!("expected temporary bindings for constructor arguments");
        };
        let ExprKind::Call {
            type_arguments,
            arguments,
            ..
        } = &result.kind
        else {
            panic!("expected a constructor call");
        };
        let width = library.bindings[1].ty();
        assert_eq!(type_arguments, std::slice::from_ref(width));
        assert_eq!(
            arguments[1],
            TypedExpr {
                ty: width.clone(),
                kind: ExprKind::Reference(bindings[1].id)
            }
        );
        assert_eq!(
            bindings[1].expr,
            TypedExpr {
                ty: width.clone(),
                kind: ExprKind::Reference(ValueId(1))
            }
        );
    }

    #[test]
    fn a_default_is_checked_even_when_the_tag_supplies_the_argument() {
        let module = parse_from_str(
            "type Width: {} type Height: {}
             width: Width height: Height
             @tag type Panel = [@default(= height) size: Width] {}
             supplied = <Panel size=(width)/>",
        )
        .unwrap();
        assert!(
            matches!(check_bindings(&module), Err(CheckError::TypeMismatch { expected, actual, .. }) if expected == "Width" && actual == "Height")
        );
    }

    #[test]
    fn positional_constructor_calls_still_require_all_arguments() {
        let module = parse_from_str(
            "type Width: {} width: Width @tag type Panel = [@default(= width) size: Width] {} panel = Panel()",
        )
        .unwrap();
        assert!(matches!(
            check_bindings(&module),
            Err(CheckError::ArgumentCount {
                expected: 1,
                actual: 0,
                ..
            })
        ));
    }

    #[test]
    fn a_default_supplies_the_type_of_an_unannotated_constructor_parameter() {
        let module = parse_from_str(
            "type Width: {} width: Width
             @tag type Panel = [@default(= width) size] {}
             panel = <Panel/>",
        )
        .unwrap();
        let library = check_bindings(&module).unwrap();
        let definition = library.type_definition(TypeId(1)).unwrap();
        assert_eq!(&definition.parameters[0].1, library.bindings[0].ty());
    }

    #[test]
    fn a_default_attribute_requires_one_expression() {
        for (attributes, expected) in [
            (
                "@default(width)",
                "@default requires an expression written as @default(= expression)",
            ),
            (
                "@default(= width) @default(= width)",
                "duplicate @default attribute",
            ),
        ] {
            let source = format!(
                "type Width: {{}} width: Width @tag type Panel = [{attributes} size: Width] {{}}"
            );
            let module = parse_from_str(&source).unwrap();
            assert!(
                matches!(check_bindings(&module), Err(CheckError::Resolve(ResolveError::InvalidDefault { message, cursor: Some(_) })) if message == expected)
            );
        }
    }

    #[test]
    fn tag_shape_and_attribute_errors_are_reported() {
        for (source, message) in [
            (
                "type Panel = [] {} panel = <Panel/>",
                "\"Panel\" has no @tag attribute",
            ),
            (
                "@tag(label) type Panel = [] {}",
                "@tag does not take an argument",
            ),
            ("@tag @tag type Panel = [] {}", "duplicate @tag attribute"),
            ("@tag type Panel: {}", "@tag requires a constructor"),
            (
                "type A: {} @tag type Panel = [width: A] {} panel = <Panel/>",
                "missing tag argument \"width\"",
            ),
            (
                "@tag type Panel = [] {} panel = <Panel width=(missing)/>",
                "unknown tag argument \"width\"",
            ),
            (
                "type A: {} @tag type Panel = [width: A] {} panel = <Panel width=(a) width=(a)/>",
                "duplicate tag argument \"width\"",
            ),
        ] {
            let module = parse_from_str(source).unwrap();
            assert!(
                matches!(
                    check_bindings(&module),
                    Err(CheckError::Resolve(ResolveError::InvalidTag { message: actual, cursor: Some(_) })) if actual == message
                ),
                "{source}"
            );
        }
    }

    #[test]
    fn a_body_retains_typed_local_bindings_even_with_forward_references() {
        let module = parse_from_str(
            "type Width: {}
             source: Width
             value = (first) {
                 first = second
                 second = source
             }",
        )
        .unwrap();
        let width = Type::Named {
            target: TypeTarget::Declaration(TypeId(0)),
            arguments: vec![],
        };
        let reference = |id| TypedExpr {
            ty: width.clone(),
            kind: ExprKind::Reference(ValueId(id)),
        };
        assert_eq!(
            check_bindings(&module).unwrap().bindings[1].body,
            BindingBody::Definition(TypedExpr {
                ty: width.clone(),
                kind: ExprKind::Body {
                    result: Box::new(reference(2)),
                    bindings: vec![
                        LocalBinding {
                            id: ValueId(2),
                            expr: reference(3)
                        },
                        LocalBinding {
                            id: ValueId(3),
                            expr: reference(0)
                        },
                    ]
                    .into(),
                },
            })
        );
    }

    #[test]
    fn a_local_initializer_can_supply_a_lambda_parameter_requirement() {
        let module = parse_from_str(
            "type Width: {}
             draw: [Width] Width
             render = [x] (result) { result = draw(x) }",
        )
        .unwrap();
        let width = Type::Named {
            target: TypeTarget::Declaration(TypeId(0)),
            arguments: vec![],
        };
        assert_eq!(
            check_bindings(&module).unwrap().bindings[1].ty(),
            &Type::Function {
                parameters: vec![width.clone()],
                result: Box::new(width)
            }
        );
    }

    #[test]
    fn a_local_binding_cycle_reports_the_reference_that_closes_it() {
        let text = "value = (a) { a = b b = a }";
        let module = parse_from_str(text).unwrap();
        assert_eq!(
            check_bindings(&module),
            Err(CheckError::CannotInferCycle {
                name: "a".into(),
                cursor: Some(Cursor::default().advanced(text[..text.rfind('a').unwrap()].chars())),
            })
        );
    }

    #[test]
    fn a_body_result_does_not_supply_the_type_of_a_local_initializer() {
        let text = "type Width: {}\nvalue = (items) { items = *() }: *Width";
        let module = parse_from_str(text).unwrap();
        assert_eq!(
            check_bindings(&module),
            Err(CheckError::CannotInferArrayElement {
                cursor: Some(
                    Cursor::default().advanced(text[..text.rfind("items").unwrap()].chars())
                ),
            })
        );
    }

    #[test]
    fn a_lambda_keeps_the_type_and_identity_of_its_parameter() {
        let module = parse_from_str("type Width: {}\nid = [x: Width] x").unwrap();
        let checked = check_bindings(&module).unwrap();
        let width = Type::Named {
            target: TypeTarget::Declaration(TypeId(0)),
            arguments: vec![],
        };
        assert_eq!(
            checked.bindings,
            vec![Binding {
                name: "id".into(),
                body: BindingBody::Definition(TypedExpr {
                    ty: Type::Function {
                        parameters: vec![width.clone()],
                        result: Box::new(width.clone()),
                    },
                    kind: ExprKind::Lambda {
                        parameters: vec![ValueId(1)],
                        body: Box::new(TypedExpr {
                            ty: width,
                            kind: ExprKind::Reference(ValueId(1))
                        }),
                    },
                }),
            }]
        );
    }

    #[test]
    fn an_expected_function_type_supplies_the_lambda_parameter_type() {
        let module = parse_from_str(
            "type Width: {}
             apply<T>: [[T] T, T] T
             width: Width
             value = apply([x] x, width)",
        )
        .unwrap();
        let width = Type::Named {
            target: TypeTarget::Declaration(TypeId(0)),
            arguments: vec![],
        };
        assert_eq!(
            binding_types(&module)[2],
            BindingType {
                name: "value".into(),
                ty: width
            }
        );
    }

    #[test]
    fn an_unannotated_parameter_without_an_expected_type_is_reported() {
        let module = parse_from_str("id = [x] x").unwrap();
        assert_eq!(
            check_bindings(&module),
            Err(CheckError::CannotInferParameter {
                name: "x".into(),
                cursor: Some(Cursor::default().advanced("id = [".chars())),
            })
        );
    }

    #[test]
    fn a_lambda_parameter_accepts_every_alternative_allowed_by_its_use() {
        let module = parse_from_str(
            "type Width: {}
             type Height: {}
             type Canvas: {}
             draw: [Width | Height] Canvas
             render = [x] draw(x)",
        )
        .unwrap();
        let checked = check_bindings(&module).unwrap();
        let ty = |index| Type::Named {
            target: TypeTarget::Declaration(TypeId(index)),
            arguments: vec![],
        };
        assert_eq!(
            checked.bindings[1].ty(),
            &Type::Function {
                parameters: vec![Type::Union(vec![ty(0), ty(1)])],
                result: Box::new(ty(2)),
            }
        );
    }

    #[test]
    fn a_lambda_parameter_uses_the_intersection_of_body_requirements() {
        let module = parse_from_str(
            "type Width: {}
             type Height: {}
             type Depth: {}
             draw: [Width | Height] Width
             measure: [Height | Depth] Depth
             f = [x] *(x, draw(x), measure(x))",
        )
        .unwrap();
        let checked = check_bindings(&module).unwrap();
        let ty = |index| Type::Named {
            target: TypeTarget::Declaration(TypeId(index)),
            arguments: vec![],
        };
        let result = Type::Array(Box::new(Type::Union(vec![ty(1), ty(0), ty(2)])));
        assert_eq!(
            checked.bindings[2].body,
            BindingBody::Definition(TypedExpr {
                ty: Type::Function {
                    parameters: vec![ty(1)],
                    result: Box::new(result.clone()),
                },
                kind: ExprKind::Lambda {
                    parameters: vec![ValueId(3)],
                    body: Box::new(TypedExpr {
                        ty: result,
                        kind: ExprKind::Array(vec![
                            TypedExpr {
                                ty: ty(1),
                                kind: ExprKind::Reference(ValueId(3)),
                            },
                            TypedExpr {
                                ty: ty(0),
                                kind: ExprKind::Call {
                                    callee: Box::new(TypedExpr {
                                        ty: Type::Function {
                                            parameters: vec![Type::Union(vec![ty(0), ty(1)])],
                                            result: Box::new(ty(0)),
                                        },
                                        kind: ExprKind::Reference(ValueId(0)),
                                    }),
                                    type_arguments: vec![],
                                    arguments: vec![TypedExpr {
                                        ty: ty(1),
                                        kind: ExprKind::Reference(ValueId(3)),
                                    }],
                                },
                            },
                            TypedExpr {
                                ty: ty(2),
                                kind: ExprKind::Call {
                                    callee: Box::new(TypedExpr {
                                        ty: Type::Function {
                                            parameters: vec![Type::Union(vec![ty(1), ty(2)])],
                                            result: Box::new(ty(2)),
                                        },
                                        kind: ExprKind::Reference(ValueId(1)),
                                    }),
                                    type_arguments: vec![],
                                    arguments: vec![TypedExpr {
                                        ty: ty(1),
                                        kind: ExprKind::Reference(ValueId(3)),
                                    }],
                                },
                            },
                        ]),
                    }),
                },
            })
        );
    }

    #[test]
    fn disjoint_body_requirements_are_reported_at_the_parameter() {
        let text = "type Width: {}\ntype Height: {}\ndraw: [Width] Width\nmeasure: [Height] Height\nf = [x] *(draw(x), measure(x))";
        let module = parse_from_str(text).unwrap();
        assert_eq!(
            check_bindings(&module),
            Err(CheckError::ConflictingParameterRequirements {
                name: "x".into(),
                requirements: vec!["Width".into(), "Height".into()],
                cursor: Some(
                    Cursor::default().advanced(text[..text.find("[x]").unwrap() + 1].chars())
                ),
            })
        );
    }

    #[test]
    fn type_ascription_and_call_parameters_provide_types_for_empty_arrays() {
        let module = parse_from_str(
            "type Width: {}
             take: [*Width] Width
             empty = *(): *Width
             result = take(*())",
        )
        .unwrap();
        let width = Type::Named {
            target: TypeTarget::Declaration(TypeId(0)),
            arguments: vec![],
        };
        let array = Type::Array(Box::new(width.clone()));
        assert_eq!(
            binding_types(&module),
            vec![
                BindingType {
                    name: "take".into(),
                    ty: Type::Function {
                        parameters: vec![array.clone()],
                        result: Box::new(width.clone())
                    },
                },
                BindingType {
                    name: "empty".into(),
                    ty: array
                },
                BindingType {
                    name: "result".into(),
                    ty: width
                },
            ]
        );
    }

    #[test]
    fn an_empty_array_without_an_expected_type_is_reported() {
        let module = parse_from_str("empty = *()").unwrap();
        assert_eq!(
            check_bindings(&module),
            Err(CheckError::CannotInferArrayElement {
                cursor: Some(Cursor::default())
            })
        );
    }

    #[test]
    fn ascription_can_widen_a_type_to_a_union() {
        let module = parse_from_str(
            "type Width: {}
             type InvalidWidth: {}
             source: Width
             take: [InvalidWidth | Width] Width
             value = source: Width | InvalidWidth
             result = take(value)",
        )
        .unwrap();
        let width = Type::Named {
            target: TypeTarget::Declaration(TypeId(0)),
            arguments: vec![],
        };
        let invalid = Type::Named {
            target: TypeTarget::Declaration(TypeId(1)),
            arguments: vec![],
        };
        assert_eq!(
            &binding_types(&module)[2..],
            [
                BindingType {
                    name: "value".into(),
                    ty: Type::Union(vec![width.clone(), invalid])
                },
                BindingType {
                    name: "result".into(),
                    ty: width
                },
            ]
        );
    }

    #[test]
    fn a_union_is_rejected_if_any_alternative_cannot_be_passed_to_the_parameter() {
        let text = "type Width: {}\ntype InvalidWidth: {}\nsource: Width | InvalidWidth\ntake: [Width] Width\nvalue = take(source)";
        let module = parse_from_str(text).unwrap();
        assert_eq!(
            check_bindings(&module),
            Err(CheckError::TypeMismatch {
                expected: "Width".into(),
                actual: "Width | InvalidWidth".into(),
                cursor: Some(
                    Cursor::default().advanced(text[..text.rfind("source").unwrap()].chars())
                ),
            })
        );
    }

    #[test]
    fn an_array_without_an_expected_type_combines_its_element_types() {
        let module = parse_from_str(
            "type Width: {}
             type Height: {}
             width: Width
             height: Height
             values = *(width, height, width)",
        )
        .unwrap();
        let name = |index| Type::Named {
            target: TypeTarget::Declaration(TypeId(index)),
            arguments: vec![],
        };
        assert_eq!(
            binding_types(&module)[2],
            BindingType {
                name: "values".into(),
                ty: Type::Array(Box::new(Type::Union(vec![name(0), name(1)]))),
            }
        );
    }

    #[test]
    fn bindings_infer_the_type_of_a_reference_and_of_a_call() {
        let module = parse_from_str(
            "type Width: {}
             type Canvas: {}
             image = draw(value)
             value = source
             source: Width
             draw: [Width] Canvas",
        )
        .unwrap();
        let width = Type::Named {
            target: TypeTarget::Declaration(TypeId(0)),
            arguments: vec![],
        };
        let canvas = Type::Named {
            target: TypeTarget::Declaration(TypeId(1)),
            arguments: vec![],
        };
        assert_eq!(
            binding_types(&module),
            vec![
                BindingType {
                    name: "image".into(),
                    ty: canvas.clone()
                },
                BindingType {
                    name: "value".into(),
                    ty: width.clone()
                },
                BindingType {
                    name: "source".into(),
                    ty: width.clone()
                },
                BindingType {
                    name: "draw".into(),
                    ty: Type::Function {
                        parameters: vec![width],
                        result: Box::new(canvas)
                    },
                },
            ]
        );
    }

    #[test]
    fn a_call_reports_the_actual_and_expected_types_at_the_argument() {
        let text = "type Width: {}\ntype Height: {}\ntype Canvas: {}\nsource: Width\ndraw: [Height] Canvas\nimage = draw(source)";
        let module = parse_from_str(text).unwrap();
        assert_eq!(
            check_bindings(&module),
            Err(CheckError::TypeMismatch {
                expected: "Height".into(),
                actual: "Width".into(),
                cursor: Some(
                    Cursor::default().advanced(text[..text.rfind("source").unwrap()].chars())
                ),
            })
        );
    }

    #[test]
    fn a_cycle_without_a_known_type_is_reported_at_the_reference() {
        let module = parse_from_str("a = b\nb = a").unwrap();
        assert_eq!(
            check_bindings(&module),
            Err(CheckError::CannotInferCycle {
                name: "a".into(),
                cursor: Some(Cursor::default().advanced("a = b\nb = ".chars())),
            })
        );
    }
}

#[cfg(test)]
mod diagnostic_tests {
    use super::*;
    use crate::parse_from_str;

    #[test]
    fn separately_checked_libraries_have_separate_name_scopes() {
        let provider = parse_from_str("type A: {} shared: A").unwrap();
        let consumer = parse_from_str("value = shared").unwrap();

        assert_eq!(
            analyze(&provider).unwrap().bindings[0].name.as_ref(),
            "shared"
        );
        assert!(matches!(
            analyze(&consumer).unwrap_err().as_slice(),
            [CheckError::Resolve(ResolveError::UnknownValue { name, .. })] if name.as_ref() == "shared"
        ));
    }

    #[test]
    fn independent_errors_are_reported_once_across_forward_dependencies() {
        let module = parse_from_str(
            "type A: {} type B: {}
             a: A b: B
             dependent = broken
             dependentAgain = dependent
             broken = a: B
             separate = b: A",
        )
        .unwrap();
        let errors = analyze(&module).unwrap_err();
        assert_eq!(errors.len(), 2);
        assert!(
            matches!(&errors[0], CheckError::TypeMismatch { expected, actual, .. }
            if expected == "B" && actual == "A")
        );
        assert!(
            matches!(&errors[1], CheckError::TypeMismatch { expected, actual, .. }
            if expected == "A" && actual == "B")
        );
    }

    #[test]
    fn ambiguous_names_do_not_hide_independent_errors_or_duplicate_their_diagnostics() {
        let module = parse_from_str(
            "type A: {} type B: {}
             type Duplicate: [] {}
             type Duplicate: {}
             a: A b: B
             repeated = a
             repeated = b
             dependent = repeated
             aliasType: Duplicate
             constructed = Duplicate()
             invalid = a: B",
        )
        .unwrap();
        let errors = analyze(&module).unwrap_err();
        assert!(matches!(
            errors.as_slice(),
            [
                CheckError::Resolve(ResolveError::DuplicateType { .. }),
                CheckError::Resolve(ResolveError::DuplicateValue { .. }),
                CheckError::TypeMismatch { .. }
            ]
        ));
    }

    #[test]
    fn referring_to_an_unsupported_module_preserves_its_original_diagnostic() {
        let module = parse_from_str(
            "module unavailable
             type A: {} a: A
             imported = unavailable.value
             declared: unavailable.A
             bad = a()",
        )
        .unwrap();
        let errors = analyze(&module).unwrap_err();
        assert!(matches!(
            errors.as_slice(),
            [
                CheckError::Resolve(ResolveError::Unsupported {
                    construct: "module declarations",
                    ..
                }),
                CheckError::NotCallable { .. }
            ]
        ));
    }

    #[test]
    fn name_resolution_and_type_errors_can_be_reported_together() {
        let module = parse_from_str(
            "type A: {} type B: {}
             a: A
             unresolved = missing
             dependent = unresolved
             unknown: MissingType
             typed = a: B",
        )
        .unwrap();
        let errors = analyze(&module).unwrap_err();
        assert_eq!(errors.len(), 3);
        assert!(errors.iter().any(|error| matches!(
            error, CheckError::Resolve(ResolveError::UnknownValue { name, .. }) if name.as_ref() == "missing"
        )));
        assert!(errors.iter().any(|error| matches!(
            error, CheckError::Resolve(ResolveError::UnknownType { name, .. }) if name.as_ref() == "MissingType"
        )));
        assert!(
            errors
                .iter()
                .any(|error| matches!(error, CheckError::TypeMismatch { .. }))
        );
    }

    #[test]
    fn a_failed_type_definition_does_not_add_member_or_constructor_errors() {
        let module = parse_from_str(
            "type A: {} type B: {}
             a: A
             type Broken = [item: A] { result = item: B }
             constructed = Broken(a)
             member = constructed.result
             separate = a()",
        )
        .unwrap();
        let errors = analyze(&module).unwrap_err();
        assert_eq!(errors.len(), 2);
        assert!(matches!(errors[0], CheckError::TypeMismatch { .. }));
        assert!(matches!(errors[1], CheckError::NotCallable { .. }));
    }

    #[test]
    fn a_cycle_reports_once_and_leaves_an_independent_error_visible() {
        let module = parse_from_str(
            "type A: {} a: A
             first = second
             second = first
             dependent = first
             separate = a()",
        )
        .unwrap();
        let errors = analyze(&module).unwrap_err();
        assert_eq!(errors.len(), 2);
        assert!(
            errors
                .iter()
                .any(|error| matches!(error, CheckError::CannotInferCycle { .. }))
        );
        assert!(
            errors
                .iter()
                .any(|error| matches!(error, CheckError::NotCallable { .. }))
        );
    }

    #[test]
    fn mutually_recursive_definitions_use_the_types_known_from_their_own_bodies() {
        for definitions in [
            "f = [x] g(x) g = [x: Item] (f(x): Item)",
            "g = [x: Item] (f(x): Item) f = [x] g(x)",
        ] {
            let module =
                parse_from_str(&format!("type Item: {{}} item: Item {definitions}")).unwrap();
            let checked = analyze(&module).unwrap();
            let item = checked.bindings[0].ty();
            let signature = Type::Function {
                parameters: vec![item.clone()],
                result: Box::new(item.clone()),
            };
            assert_eq!(checked.bindings[1].ty(), &signature);
            assert_eq!(checked.bindings[2].ty(), &signature);
        }
    }

    #[test]
    fn an_unrelated_use_cannot_determine_a_recursive_definition() {
        let module = parse_from_str(
            "type Item: {} item: Item
             require: [[Item] Item] Item
             use = require(f)
             f = [x] g(x)
             g = [x: Item] f(x)
             separate = item()",
        )
        .unwrap();
        let errors = analyze(&module).unwrap_err();
        assert_eq!(errors.len(), 2, "{errors:?}");
        assert!(errors.iter().any(|error| matches!(
            error, CheckError::CannotInferCycle { name, .. } if name.as_ref() == "f" || name.as_ref() == "g"
        )));
        assert!(
            errors
                .iter()
                .any(|error| matches!(error, CheckError::NotCallable { .. }))
        );
    }

    #[test]
    fn a_recursive_call_can_use_part_of_a_higher_order_signature() {
        let module = parse_from_str(
            "type Item: {} item: Item
             f = [x] (g(x)(x): Item)
             g = [x: Item] [y] f(y)",
        )
        .unwrap();
        let checked = analyze(&module).unwrap();
        let item = checked.bindings[0].ty();
        let f = Type::Function {
            parameters: vec![item.clone()],
            result: Box::new(item.clone()),
        };
        assert_eq!(checked.bindings[1].ty(), &f);
        assert_eq!(
            checked.bindings[2].ty(),
            &Type::Function {
                parameters: vec![item.clone()],
                result: Box::new(f)
            },
        );
    }

    #[test]
    fn a_scoped_definition_can_use_a_recursive_signature_to_constrain_its_capture() {
        let module = parse_from_str(
            "type Item: {} item: Item
             f = [x] ((local) { local = g(x) })
             g = [x: Item] (f(x): Item)",
        )
        .unwrap();
        let checked = analyze(&module).unwrap();
        let item = checked.bindings[0].ty();
        let signature = Type::Function {
            parameters: vec![item.clone()],
            result: Box::new(item.clone()),
        };
        assert_eq!(checked.bindings[1].ty(), &signature);
        assert_eq!(checked.bindings[2].ty(), &signature);
    }

    #[test]
    fn recursive_generic_signatures_are_substituted_at_each_reference() {
        let module = parse_from_str(
            "type A: {} type B: {} a: A b: B
             f<T> = [x] (g<T>(x)(x): T)
             g<T> = [x: T] [y] f<T>(y)
             first = f(a)
             second = f(b)",
        )
        .unwrap();
        let checked = analyze(&module).unwrap();
        assert_eq!(checked.bindings[4].ty(), checked.bindings[0].ty());
        assert_eq!(checked.bindings[5].ty(), checked.bindings[1].ty());
    }

    #[test]
    fn a_definition_that_would_require_an_infinite_type_stays_unresolved() {
        let module = parse_from_str("type Item: {} f = [x: Item] f").unwrap();
        let errors = analyze(&module).unwrap_err();
        assert!(matches!(
            errors.as_slice(),
            [CheckError::CannotInferCycle { .. }]
        ));
    }

    #[test]
    fn a_failed_cycle_is_reported_before_checking_a_dependent_use() {
        for definitions in [
            "use = require(f) f = g: Item g = [x: Item] f",
            "use = require(g) g = [x: Item] f f = g: Item",
        ] {
            let module = parse_from_str(&format!(
                "type Item: {{}} type Other: {{}} require: [Other] Other {definitions}"
            ))
            .unwrap();
            let errors = analyze(&module).unwrap_err();
            assert!(
                matches!(
                    errors.as_slice(),
                    [CheckError::TypeMismatch { expected, .. }] if expected == "Item"
                ),
                "{errors:?}"
            );
        }
    }

    #[test]
    fn an_unreachable_self_reference_does_not_make_a_definition_cyclic() {
        let module = parse_from_str(
            "type A: {} a: A
             value = ?(a)[[hit: A] hit, [rest] value]",
        )
        .unwrap();
        let checked = analyze(&module).unwrap();
        assert_eq!(checked.bindings[1].ty(), checked.bindings[0].ty());
        assert_eq!(checked.warnings.len(), 1);
    }
}

impl<'a, 's> TypeChecker<'a, 's> {
    pub(super) fn type_scope(&self) -> TypeScope<'a, 's, '_> {
        TypeScope {
            scope: self.definition_scope(),
            declarations: self.declarations,
            parameters: &self.type_parameters,
        }
    }

    fn definition_scope(&self) -> &'s ModuleScope<'a> {
        match self.checking_definition {
            Some(Definition::Type(id)) => self.type_scopes[id.0],
            Some(Definition::Binding(id)) => self.value_scopes[id.0],
            None => self.scope,
        }
    }
}
