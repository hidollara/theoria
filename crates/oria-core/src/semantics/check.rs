mod branch;
mod constraints;
mod generic;
mod inference;
mod members;

pub use self::branch::MatchType;
use self::constraints::{ApplicationTypes, BindingSolution, ConstraintWork, Signature, SolveStep};
use self::generic::CallTypeParameters;
use self::inference::ParameterRequirements;
pub use self::members::{CheckedTypeDefinition, MemberDeclaration, MemberId};
use self::members::{DeclaredMembers, MemberState, TypeBody, TypeCandidates, collect_members};
use super::{
    ModuleScope, ResolveError, Type, TypeDeclaration, TypeId, TypeTarget, ValueId, resolve_type,
    resolve_type_with,
    values::{ValueTarget, resolve_definition, resolve_type_body},
};
use crate::{Cursor, syntax};
use std::{collections::HashMap, error::Error, fmt, ops::Range, ptr, rc::Rc};

#[derive(Debug, PartialEq, Eq)]
pub struct CheckedBindings {
    declarations: Vec<TypeDeclaration>,
    members: Vec<Option<DeclaredMembers>>,
    pub bindings: Vec<CheckedBinding>,
    pub warnings: Vec<CheckWarning>,
}

impl CheckedBindings {
    pub fn binding(&self, id: ValueId) -> Option<&CheckedBinding> {
        self.bindings.get(id.0)
    }

    pub fn type_declaration(&self, id: TypeId) -> Option<&TypeDeclaration> {
        self.declarations.get(id.0)
    }

    pub fn member_declaration(&self, id: MemberId) -> Option<&MemberDeclaration> {
        self.members
            .get(id.owner.0)?
            .as_ref()?
            .members
            .get(id.index)
    }

    pub fn type_definition(&self, id: TypeId) -> Option<&CheckedTypeDefinition> {
        self.members.get(id.0)?.as_ref()?.definition.as_ref()
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct CheckedLibrary {
    pub checked: CheckedBindings,
    modules: Vec<Range<usize>>,
}

impl CheckedLibrary {
    /// Bindings belonging to the module at this zero-based input index.
    pub fn module_bindings(&self, module: usize) -> Option<&[CheckedBinding]> {
        self.checked.bindings.get(self.modules.get(module)?.clone())
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct LibraryDiagnostic {
    /// Zero-based index of the module containing the root cause.
    pub module: usize,
    pub error: CheckError,
}

#[derive(Debug, PartialEq, Eq)]
pub struct CheckedBinding {
    pub name: Box<str>,
    pub body: CheckedBindingBody,
}

impl CheckedBinding {
    pub fn ty(&self) -> &Type {
        match &self.body {
            CheckedBindingBody::Declaration(ty) => ty,
            CheckedBindingBody::Definition(expr) => &expr.ty,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum CheckedBindingBody {
    Declaration(Type),
    Definition(TypedExpr),
}

#[derive(Debug, PartialEq, Eq)]
pub struct TypedExpr {
    pub ty: Type,
    pub kind: ExprKind,
}

impl TypedExpr {
    fn collect_warnings(&self, warnings: &mut Vec<CheckWarning>) {
        let children = match &self.kind {
            ExprKind::Reference(_) | ExprKind::Constructor(_) => return,
            ExprKind::Member { base: inner, .. }
            | ExprKind::Ascribed(inner)
            | ExprKind::Specialized { target: inner, .. }
            | ExprKind::Lambda { body: inner, .. } => {
                inner.collect_warnings(warnings);
                return;
            }
            ExprKind::Body { result, bindings } => {
                result.collect_warnings(warnings);
                for binding in bindings {
                    binding.expr.collect_warnings(warnings);
                }
                return;
            }
            ExprKind::Call {
                callee, arguments, ..
            } => {
                callee.collect_warnings(warnings);
                arguments
            }
            ExprKind::Match {
                arguments,
                branches,
                unreachable_branches,
            } => {
                for argument in arguments {
                    argument.collect_warnings(warnings);
                }
                warnings.extend(
                    unreachable_branches
                        .iter()
                        .map(|&cursor| CheckWarning::UnreachableBranch { cursor }),
                );
                branches
            }
            ExprKind::Array(items) => items,
        };
        for child in children {
            child.collect_warnings(warnings);
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct LocalBinding {
    pub id: ValueId,
    pub expr: TypedExpr,
}

#[derive(Debug, PartialEq, Eq)]
pub enum ExprKind {
    Reference(ValueId),
    Constructor(TypeId),
    Specialized {
        target: Box<TypedExpr>,
        type_arguments: Vec<Type>,
    },
    Member {
        base: Box<TypedExpr>,
        member: MemberId,
        type_arguments: Vec<Type>,
    },
    Ascribed(Box<TypedExpr>),
    Array(Vec<TypedExpr>),
    Body {
        result: Box<TypedExpr>,
        bindings: Vec<LocalBinding>,
    },
    Lambda {
        parameters: Vec<ValueId>,
        body: Box<TypedExpr>,
    },
    Call {
        callee: Box<TypedExpr>,
        type_arguments: Vec<Type>,
        arguments: Vec<TypedExpr>,
    },
    Match {
        arguments: Vec<TypedExpr>,
        branches: Vec<TypedExpr>,
        unreachable_branches: Vec<Option<Cursor>>,
    },
}

#[derive(Debug, PartialEq, Eq)]
pub enum CheckWarning {
    UnreachableBranch { cursor: Option<Cursor> },
}

impl fmt::Display for CheckWarning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnreachableBranch { .. } => f.write_str("unreachable match branch"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CheckError {
    Resolve(ResolveError),
    CannotInferDefinition {
        name: Box<str>,
        cursor: Option<Cursor>,
    },
    CannotInferCycle {
        name: Box<str>,
        cursor: Option<Cursor>,
    },
    NotCallable {
        actual: String,
        cursor: Option<Cursor>,
    },
    UnknownMember {
        owner: String,
        name: Box<str>,
        cursor: Option<Cursor>,
    },
    ArgumentCount {
        expected: usize,
        actual: usize,
        cursor: Option<Cursor>,
    },
    UncoveredMatchInputs {
        inputs: Vec<String>,
        cursor: Option<Cursor>,
    },
    TypeMismatch {
        expected: String,
        actual: String,
        cursor: Option<Cursor>,
    },
    CannotInferArrayElement {
        cursor: Option<Cursor>,
    },
    CannotInferParameter {
        name: Box<str>,
        cursor: Option<Cursor>,
    },
    ConflictingParameterRequirements {
        name: Box<str>,
        requirements: Vec<String>,
        cursor: Option<Cursor>,
    },
    CannotInferTypeArgument {
        parameter: Box<str>,
        cursor: Option<Cursor>,
    },
    ConflictingTypeArgument {
        parameter: Box<str>,
        first: String,
        second: String,
        cursor: Option<Cursor>,
    },
    Unsupported {
        construct: &'static str,
        cursor: Option<Cursor>,
    },
}

impl CheckError {
    fn needs_expected_type(&self) -> bool {
        matches!(
            self,
            Self::CannotInferArrayElement { .. }
                | Self::CannotInferParameter { .. }
                | Self::CannotInferTypeArgument { .. }
        )
    }
}

impl fmt::Display for CheckError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Resolve(cause) => cause.fmt(f),
            Self::CannotInferDefinition { name, .. } => {
                write!(f, "cannot infer the type of {name:?}")
            }
            Self::CannotInferCycle { name, .. } => {
                write!(f, "cannot infer the type of {name:?} through a cycle")
            }
            Self::NotCallable { actual, .. } => write!(f, "cannot call a value of type {actual}"),
            Self::UnknownMember { owner, name, .. } => {
                write!(f, "type {owner} has no member {name:?}")
            }
            Self::ArgumentCount {
                expected, actual, ..
            } => {
                write!(f, "expected {expected} arguments, got {actual}")
            }
            Self::UncoveredMatchInputs { inputs, .. } => {
                write!(f, "no branch covers ({})", inputs.join(", "))
            }
            Self::TypeMismatch {
                expected, actual, ..
            } => {
                write!(f, "expected {expected}, got {actual}")
            }
            Self::CannotInferArrayElement { .. } => {
                f.write_str("cannot infer the element type of an empty array")
            }
            Self::CannotInferParameter { name, .. } => {
                write!(f, "cannot infer the type of parameter {name:?}")
            }
            Self::ConflictingParameterRequirements {
                name, requirements, ..
            } => {
                write!(
                    f,
                    "parameter {name:?} must satisfy {}",
                    requirements.join(" and ")
                )
            }
            Self::CannotInferTypeArgument { parameter, .. } => {
                write!(f, "cannot infer type argument {parameter:?}")
            }
            Self::ConflictingTypeArgument {
                parameter,
                first,
                second,
                ..
            } => {
                write!(
                    f,
                    "conflicting types for {parameter:?}: {first} and {second}"
                )
            }
            Self::Unsupported { construct, .. } => {
                write!(f, "type checking for {construct} is not supported yet")
            }
        }
    }
}

impl Error for CheckError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Resolve(cause) => Some(cause),
            _ => None,
        }
    }
}

/// Check binding definitions in one module.
pub fn check_bindings(module: &syntax::Module) -> Result<CheckedBindings, CheckError> {
    check_bindings_all(module).map_err(|mut errors| errors.remove(0))
}

/// Check a module and report the independent causes that prevented type checking.
pub fn check_bindings_all(module: &syntax::Module) -> Result<CheckedBindings, Vec<CheckError>> {
    check_library(std::slice::from_ref(module))
        .map(|library| library.checked)
        .map_err(|diagnostics| {
            diagnostics
                .into_iter()
                .map(|diagnostic| diagnostic.error)
                .collect()
        })
}

/// Check a library's modules in one analysis, keeping each module's names within its scope.
pub fn check_library(modules: &[syntax::Module]) -> Result<CheckedLibrary, Vec<LibraryDiagnostic>> {
    let mut declarations = Vec::new();
    let mut next_id = 0;
    let mut errors = Vec::new();
    let scopes: Vec<_> = modules
        .iter()
        .enumerate()
        .map(|(index, module)| {
            let mut scope_errors = Vec::new();
            let mut scope = ModuleScope::collect_all(module, &mut declarations, &mut scope_errors);
            scope.module = index;
            scope.register_values(module, &mut next_id, &mut scope_errors);
            errors.extend(scope_errors.into_iter().map(|error| LibraryDiagnostic {
                module: index,
                error: CheckError::Resolve(error),
            }));
            scope
        })
        .collect();
    let mut bindings = Vec::new();
    let mut members: Vec<_> = (0..declarations.len()).map(|_| None).collect();
    let module_bindings = modules
        .iter()
        .zip(&scopes)
        .map(|(module, scope)| {
            let start = bindings.len();
            collect_bindings(
                module,
                scope,
                &declarations,
                &mut bindings,
                &mut members,
                &mut errors,
            );
            start..bindings.len()
        })
        .collect();
    let mut value_targets = HashMap::new();
    for member in members.iter_mut().flatten() {
        let MemberState::Pending(body) = member else {
            continue;
        };
        if let Err(error) = resolve_type_body(
            body.constructor,
            body.bindings,
            body.scope,
            &mut next_id,
            |name, target| {
                value_targets.insert(ptr::from_ref(name), target);
            },
        ) {
            *member = MemberState::Failed(record_resolve_failure(
                &mut errors,
                body.scope.module,
                error,
            ));
        }
    }
    let binding_count = bindings.len();
    let mut dependencies = vec![Vec::new(); binding_count];
    for (binding, dependencies) in bindings.iter_mut().zip(&mut dependencies) {
        let State::Pending(expr) = binding.state else {
            continue;
        };
        if let Err(error) = resolve_definition(expr, binding.scope, &mut next_id, |name, target| {
            value_targets.insert(ptr::from_ref(name), target);
            if let ValueTarget::Binding(id) = target
                && id.0 < binding_count
                && !dependencies.contains(&id)
            {
                dependencies.push(id);
            }
        }) {
            binding.state = State::Failed(record_resolve_failure(
                &mut errors,
                binding.scope.module,
                error,
            ));
        }
    }
    let empty_scope = ModuleScope::default();
    let mut checker = Checker {
        declarations: &declarations,
        members,
        type_candidates: (0..declarations.len())
            .map(|_| TypeCandidates::default())
            .collect(),
        type_signatures: HashMap::new(),
        constructor_ids_start: next_id,
        scope: scopes.first().unwrap_or(&empty_scope),
        type_parameters: Vec::new(),
        bindings,
        local_bindings: HashMap::new(),
        local_solutions: HashMap::new(),
        signatures: (0..binding_count).map(|_| None).collect(),
        incomplete_dependencies: vec![vec![]; binding_count],
        checked_dependents: vec![vec![]; binding_count + declarations.len()],
        checking_definition: None,
        value_targets,
        local_types: HashMap::new(),
        parameter_requirements: HashMap::new(),
        binding_solution: None,
        diagnostic_applications: ApplicationTypes::new(),
        errors,
        propagated_failure: None,
    };
    checker.check_definitions(&dependencies);
    if !checker.errors.is_empty() {
        return Err(checker.errors);
    }
    // Warnings come from the final typed trees.
    let mut warnings = Vec::new();
    for binding in &checker.bindings {
        if let State::Checked(expr) = &binding.state {
            expr.collect_warnings(&mut warnings);
        }
    }
    for state in checker.members.iter().flatten() {
        if let MemberState::Checked(members) = state
            && let Some(definition) = &members.definition
        {
            for binding in &definition.bindings {
                binding.expr.collect_warnings(&mut warnings);
            }
        }
    }
    let bindings = checker
        .bindings
        .into_iter()
        .map(|binding| CheckedBinding {
            name: binding.name.as_str().into(),
            body: match binding.state {
                State::Declared(ty) => CheckedBindingBody::Declaration(ty),
                State::Checked(expr) => CheckedBindingBody::Definition(expr),
                _ => unreachable!("each definition has been checked"),
            },
        })
        .collect();
    let members = checker
        .members
        .into_iter()
        .map(|member| match member {
            Some(MemberState::Checked(members)) => Some(members),
            _ => unreachable!("each type has been checked"),
        })
        .collect();
    Ok(CheckedLibrary {
        checked: CheckedBindings {
            declarations,
            members,
            bindings,
            warnings,
        },
        modules: module_bindings,
    })
}

fn collect_bindings<'a, 's>(
    module: &'a syntax::Module,
    scope: &'s ModuleScope<'a>,

    declarations: &[TypeDeclaration],
    bindings: &mut Vec<Binding<'a, 's>>,
    members: &mut [Option<MemberState<'a, 's>>],
    errors: &mut Vec<LibraryDiagnostic>,
) {
    for item in &module.items {
        match &item.item {
            syntax::ModuleItem::TypeDeclaration {
                name,
                parameters,
                constructor,
                members: declared,
            } => {
                let id = scope.types[name.as_str()];
                if skip_type_declaration(scope, name, &mut members[id.0], errors) {
                    continue;
                }
                let parameters = parameters.as_deref().unwrap_or_default();
                let declared = (|| {
                    Ok(DeclaredMembers {
                        native_constructor: constructor
                            .as_ref()
                            .map(|inputs| {
                                inputs
                                    .iter()
                                    .map(|input| {
                                        resolve_type(&input.item, parameters, scope, declarations)
                                    })
                                    .collect::<Result<Vec<_>, _>>()
                            })
                            .transpose()?,
                        members: collect_members(parameters, declared, scope, declarations)?,
                        definition: None,
                    })
                })();
                members[id.0] = Some(match declared {
                    Ok(declared) => MemberState::Checked(declared),
                    Err(error) => {
                        MemberState::Failed(record_resolve_failure(errors, scope.module, error))
                    }
                });
            }
            syntax::ModuleItem::TypeDefinition {
                name,
                parameters,
                constructor,
                bindings,
            } => {
                let id = scope.types[name.as_str()];
                if skip_type_declaration(scope, name, &mut members[id.0], errors) {
                    continue;
                }
                members[id.0] = Some(MemberState::Pending(TypeBody {
                    name,
                    type_parameters: parameters.as_deref().unwrap_or_default(),
                    constructor,
                    bindings,
                    scope,
                }));
            }
            syntax::ModuleItem::Binding {
                name,
                body,
                parameters,
            } => {
                let parameters = parameters.as_deref().unwrap_or_default();
                let Some(ValueTarget::Binding(id)) = scope.values.get(name.as_str()).copied()
                else {
                    continue;
                };
                if id.0 < bindings.len() {
                    continue;
                }
                debug_assert_eq!(id.0, bindings.len());
                let state = if let Some(error) = scope.value_errors.get(name.as_str()) {
                    State::Failed(record_resolve_failure(errors, scope.module, error.clone()))
                } else {
                    match body {
                        syntax::BindingBody::Declaration(ty) => {
                            match resolve_type(ty, parameters, scope, declarations) {
                                Ok(ty) => State::Declared(ty),
                                Err(error) => State::Failed(record_resolve_failure(
                                    errors,
                                    scope.module,
                                    error,
                                )),
                            }
                        }
                        syntax::BindingBody::Definition(expr) => State::Pending(expr),
                    }
                };
                bindings.push(Binding {
                    name,
                    parameters,
                    enclosing_type_parameters: Vec::new(),
                    scope,

                    state,
                });
            }
            _ => {}
        }
    }
}

fn skip_type_declaration(
    scope: &ModuleScope<'_>,
    name: &syntax::Identifier,
    member: &mut Option<MemberState<'_, '_>>,
    errors: &mut Vec<LibraryDiagnostic>,
) -> bool {
    if member.is_some() {
        return true;
    }
    if let Some(error) = scope.type_errors.get(name.as_str()) {
        *member = Some(MemberState::Failed(record_resolve_failure(
            errors,
            scope.module,
            error.clone(),
        )));
        return true;
    }
    false
}

fn record_resolve_failure(
    errors: &mut Vec<LibraryDiagnostic>,
    module: usize,
    error: ResolveError,
) -> usize {
    let error = CheckError::Resolve(error);
    if matches!(
        &error,
        CheckError::Resolve(
            ResolveError::DuplicateType { .. }
                | ResolveError::DuplicateValue { .. }
                | ResolveError::Unsupported { .. }
        )
    ) && let Some(id) = errors
        .iter()
        .position(|reported| reported.module == module && reported.error == error)
    {
        return id;
    }
    let id = errors.len();
    errors.push(LibraryDiagnostic { module, error });
    id
}

struct Binding<'a, 's> {
    name: &'a syntax::Identifier,
    parameters: &'a [syntax::TypeParameter],
    enclosing_type_parameters: Vec<&'a syntax::TypeParameter>,
    scope: &'s ModuleScope<'a>,
    state: State<'a>,
}

enum State<'a> {
    Pending(&'a syntax::Expr),
    Inferring,
    Declared(Type),
    Checked(TypedExpr),
    Failed(usize),
}

enum DefinitionWork<'a> {
    Unprepared,
    Solving(Box<ConstraintWork<'a>>),
    Solved(BindingSolution),
    Stopped(ApplicationTypes),
    Diagnostic,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Definition {
    Binding(ValueId),
    Type(TypeId),
}

fn unresolved_cycle<'a, T: Copy + 'a>(
    roots: impl IntoIterator<Item = ValueId>,
    dependencies: impl Fn(ValueId) -> Option<&'a [(ValueId, T)]>,
) -> Option<(ValueId, T)> {
    let mut active = std::collections::HashSet::new();
    let mut visited = std::collections::HashSet::new();
    let mut stack = Vec::new();
    for root in roots {
        stack.push((root, None, false));
        while let Some((id, reference, returning)) = stack.pop() {
            if returning {
                active.remove(&id);
                continue;
            }
            let Some(targets) = dependencies(id) else {
                continue;
            };
            if active.contains(&id) {
                return reference.map(|reference| (id, reference));
            }
            if visited.insert(id) {
                active.insert(id);
                stack.push((id, None, true));
                stack.extend(
                    targets
                        .iter()
                        .rev()
                        .map(|&(id, reference)| (id, Some(reference), false)),
                );
            }
        }
    }
    None
}

fn dependency_order(dependencies: &[Vec<ValueId>]) -> Vec<ValueId> {
    let mut dependents = vec![vec![]; dependencies.len()];
    for (index, targets) in dependencies.iter().enumerate() {
        for target in targets {
            dependents[target.0].push(ValueId(index));
        }
    }

    let mut visited = vec![false; dependencies.len()];
    let mut finished = Vec::new();
    let mut stack = Vec::new();
    for index in 0..dependencies.len() {
        stack.push((ValueId(index), false));
        while let Some((id, returning)) = stack.pop() {
            if returning {
                finished.push(id);
            } else if !std::mem::replace(&mut visited[id.0], true) {
                stack.push((id, true));
                stack.extend(
                    dependencies[id.0]
                        .iter()
                        .rev()
                        .map(|&target| (target, false)),
                );
            }
        }
    }

    // Visit the reverse edges to keep mutually dependent definitions together.
    // The resulting groups are reversed for validation of dependencies first.
    visited.fill(false);
    let mut order = Vec::new();
    let mut stack = Vec::new();
    for id in finished.into_iter().rev() {
        let start = order.len();
        stack.push(id);
        while let Some(id) = stack.pop() {
            if !std::mem::replace(&mut visited[id.0], true) {
                order.push(id);
                stack.extend(&dependents[id.0]);
            }
        }
        order[start..].sort_unstable_by_key(|id| std::cmp::Reverse(id.0));
    }
    order.reverse();
    order
}

struct Checker<'a, 's> {
    declarations: &'s [TypeDeclaration],
    members: Vec<Option<MemberState<'a, 's>>>,
    type_candidates: Vec<TypeCandidates>,
    type_signatures: HashMap<ValueId, (TypeId, Rc<Signature>)>,
    constructor_ids_start: usize,
    scope: &'s ModuleScope<'a>,

    type_parameters: Vec<&'a syntax::TypeParameter>,
    bindings: Vec<Binding<'a, 's>>,
    local_bindings: HashMap<ValueId, Binding<'a, 's>>,
    local_solutions: HashMap<ValueId, BindingSolution>,
    signatures: Vec<Option<Signature>>,
    incomplete_dependencies: Vec<Vec<(ValueId, Option<Cursor>)>>,
    checked_dependents: Vec<Vec<Definition>>,
    checking_definition: Option<Definition>,
    value_targets: HashMap<*const syntax::Identifier, ValueTarget<'a>>,
    local_types: HashMap<ValueId, Type>,
    parameter_requirements: HashMap<ValueId, ParameterRequirements>,
    binding_solution: Option<BindingSolution>,
    diagnostic_applications: ApplicationTypes,
    errors: Vec<LibraryDiagnostic>,
    propagated_failure: Option<usize>,
}

impl<'a, 's> Checker<'a, 's> {
    fn check_definitions(&mut self, dependencies: &[Vec<ValueId>]) {
        let mut pending: Vec<_> = dependency_order(dependencies)
            .into_iter()
            .filter(|id| matches!(self.bindings[id.0].state, State::Pending(_)))
            .collect();
        let mut work: Vec<_> = (0..self.bindings.len())
            .map(|_| DefinitionWork::Unprepared)
            .collect();
        let mut type_work: Vec<_> = (0..self.members.len())
            .map(|_| DefinitionWork::Unprepared)
            .collect();
        let mut checked_types = false;
        while !pending.is_empty() || !checked_types {
            let mut changed = false;
            if !checked_types {
                for (index, work) in type_work.iter_mut().enumerate() {
                    if let Some(MemberState::Pending(body)) = &self.members[index] {
                        changed |= self.advance_type_definition(TypeId(index), *body, work);
                    }
                }
            }
            for &id in &pending {
                if matches!(self.bindings[id.0].state, State::Pending(_)) {
                    changed |= self.advance_module_binding(id, &mut work[id.0]);
                }
            }
            pending.retain(|id| matches!(self.bindings[id.0].state, State::Pending(_)));
            if changed {
                continue;
            }
            if !checked_types {
                // A type body can use a binding's signature. Collect and propagate
                // these signatures before validating the constructor and its members.
                for (candidate, work) in self.type_candidates.iter_mut().zip(&mut type_work) {
                    match std::mem::replace(work, DefinitionWork::Diagnostic) {
                        DefinitionWork::Solved(solution) => candidate.solution = Some(solution),
                        DefinitionWork::Solving(constraints) => {
                            candidate.diagnostic_applications = constraints.resolved_applications();
                        }
                        DefinitionWork::Stopped(applications) => {
                            candidate.diagnostic_applications = applications;
                        }
                        _ => {}
                    }
                }
                for index in 0..self.members.len() {
                    if let Some(MemberState::Pending(body)) = &self.members[index] {
                        self.propagated_failure = None;
                        let _ = self.check_type_definition(TypeId(index), body.name.cursor);
                    }
                }
                checked_types = true;
                continue;
            }

            let mut finished = 0;
            for &id in &pending {
                finished += 1;
                if !matches!(self.bindings[id.0].state, State::Pending(_)) {
                    continue;
                }
                if matches!(work[id.0], DefinitionWork::Solving(_))
                    && let Some((target, cursor)) = self.stalled_cycle(id, &work)
                {
                    self.propagated_failure = None;
                    let error = CheckError::CannotInferCycle {
                        name: self.bindings[target.0].name.as_str().into(),
                        cursor,
                    };
                    self.fail_module_binding(target, &error);
                    // Leave this definition for the next round if it depends on the
                    // failed cycle. Its diagnostic comes from the failed binding.
                    finished -= 1;
                    break;
                }
                let needs_diagnostic = !matches!(work[id.0], DefinitionWork::Solved(_));
                self.finish_module_binding(id, &mut work[id.0]);
                if needs_diagnostic {
                    // Validating a stalled definition can provide new information to a
                    // dependent, so let the pending work see it before diagnosing it.
                    break;
                }
            }
            pending.drain(..finished);
        }
    }

    fn advance_type_definition(
        &mut self,
        owner: TypeId,
        body: TypeBody<'a, 's>,
        work: &mut DefinitionWork<'a>,
    ) -> bool {
        if matches!(
            work,
            DefinitionWork::Solved(_) | DefinitionWork::Stopped(_) | DefinitionWork::Diagnostic
        ) {
            return false;
        }
        self.propagated_failure = None;
        let previous_scope = std::mem::replace(&mut self.scope, body.scope);
        let previous_parameters = std::mem::replace(
            &mut self.type_parameters,
            body.type_parameters.iter().collect(),
        );
        let previous_definition = self.checking_definition.replace(Definition::Type(owner));
        let mut changed = false;
        if matches!(work, DefinitionWork::Unprepared) {
            *work = match self.prepare_type_constraints(owner, body) {
                Ok(Some(constraints)) => {
                    changed = true;
                    DefinitionWork::Solving(Box::new(constraints))
                }
                _ => DefinitionWork::Diagnostic,
            };
        }
        if let DefinitionWork::Solving(constraints) = work {
            let step = constraints.step(self);
            changed |= matches!(
                step,
                Ok(SolveStep::Pending { changed: true } | SolveStep::Solved(_))
            );
            if changed {
                let constructor = self.constructor_id(owner);
                self.type_signatures.insert(
                    constructor,
                    (owner, Rc::new(constraints.signature(constructor))),
                );
                let parameters = constraints.constructor_parameters();
                let mut members = Vec::with_capacity(body.bindings.len());
                for binding in body.bindings {
                    let local = &binding.item;
                    let id = self.local_id(&local.name);
                    let signature = constraints.local_signature(id);
                    if let Some(signature) = signature {
                        self.type_signatures
                            .insert(id, (owner, Rc::clone(signature)));
                    }
                    members.push(signature.and_then(|signature| {
                        Some(MemberDeclaration {
                            name: local.name.as_str().into(),
                            type_parameters: local.parameters.clone().unwrap_or_default(),
                            ty: signature.known.clone()?,
                        })
                    }));
                }
                self.type_candidates[owner.0] = TypeCandidates {
                    constructor: parameters,
                    members,
                    solution: None,
                    diagnostic_applications: ApplicationTypes::new(),
                };
            }
            match step {
                Ok(SolveStep::Pending { .. }) => {}
                Ok(SolveStep::Solved(solution)) => *work = DefinitionWork::Solved(solution),
                Ok(SolveStep::Unsupported) => {
                    *work = DefinitionWork::Stopped(constraints.resolved_applications());
                }
                _ => *work = DefinitionWork::Diagnostic,
            }
        }
        self.scope = previous_scope;
        self.type_parameters = previous_parameters;
        self.checking_definition = previous_definition;
        changed
    }

    fn constructor_id(&self, owner: TypeId) -> ValueId {
        ValueId(self.constructor_ids_start + owner.0)
    }

    fn stalled_cycle(
        &self,
        root: ValueId,
        work: &[DefinitionWork<'_>],
    ) -> Option<(ValueId, Option<Cursor>)> {
        unresolved_cycle([root], |id| {
            (matches!(self.bindings[id.0].state, State::Pending(_))
                && matches!(work[id.0], DefinitionWork::Solving(_))
                && self.inferred_binding_type(id).is_none())
            .then_some(self.incomplete_dependencies[id.0].as_slice())
        })
    }

    fn record_incomplete_dependency(&mut self, id: ValueId, cursor: Option<Cursor>) {
        if let Some(Definition::Binding(definition)) = self.checking_definition {
            let dependencies = &mut self.incomplete_dependencies[definition.0];
            if !dependencies.iter().any(|&(target, _)| target == id) {
                dependencies.push((id, cursor));
            }
        }
    }

    fn inferred_binding_type(&self, id: ValueId) -> Option<&Type> {
        self.signatures.get(id.0)?.as_ref()?.known.as_ref()
    }

    fn advance_module_binding(&mut self, id: ValueId, work: &mut DefinitionWork<'a>) -> bool {
        let binding = &self.bindings[id.0];
        let State::Pending(expr) = binding.state else {
            unreachable!("only pending module bindings can be advanced");
        };
        if binding
            .parameters
            .iter()
            .any(|parameter| !parameter.bounds.is_empty())
        {
            self.propagated_failure = None;
            let _ = self.infer_binding(id, binding.name.cursor);
            return true;
        }
        if matches!(
            work,
            DefinitionWork::Solved(_) | DefinitionWork::Stopped(_) | DefinitionWork::Diagnostic
        ) {
            return false;
        }

        let result = self.in_module_scope(id, |checker| {
            if matches!(work, DefinitionWork::Unprepared) {
                *work = match checker.prepare_definition_constraints(expr)? {
                    Some(constraints) => DefinitionWork::Solving(Box::new(constraints)),
                    None => DefinitionWork::Diagnostic,
                };
            }
            let DefinitionWork::Solving(constraints) = work else {
                return Ok(false);
            };
            let step = constraints.step(checker)?;
            let mut changed = false;
            match step {
                SolveStep::Pending { changed: progress } => {
                    if progress || checker.signatures[id.0].is_none() {
                        let signature = Some(constraints.signature(id));
                        if signature != checker.signatures[id.0] {
                            checker.signatures[id.0] = signature;
                            changed = true;
                        }
                    }
                    changed |= progress;
                }
                SolveStep::Solved(solution) => {
                    checker.signatures[id.0] = Some(constraints.signature(id));
                    *work = DefinitionWork::Solved(solution);
                    changed = true;
                }
                SolveStep::Conflict => *work = DefinitionWork::Diagnostic,
                SolveStep::Unsupported => {
                    *work = DefinitionWork::Stopped(constraints.resolved_applications())
                }
            }
            Ok(changed)
        });
        match result {
            Ok(changed) => changed,
            Err(error) => {
                self.fail_module_binding(id, &error);
                true
            }
        }
    }

    fn finish_module_binding(&mut self, id: ValueId, work: &mut DefinitionWork<'a>) {
        let binding = &self.bindings[id.0];
        let State::Pending(expr) = binding.state else {
            unreachable!("only pending module bindings can be finished");
        };
        let cursor = binding.name.cursor;
        let name = binding.name.as_str();
        if let DefinitionWork::Solving(constraints) = work
            && let Some(error) = constraints.stalled_local_cycle()
        {
            self.propagated_failure = None;
            self.fail_module_binding(id, &error);
            return;
        }
        self.bindings[id.0].state = State::Inferring;
        let result = self.in_module_scope(id, |checker| {
            let applications = match std::mem::replace(work, DefinitionWork::Diagnostic) {
                DefinitionWork::Solved(solution) => {
                    return checker.materialize_solution(expr, None, cursor, solution);
                }
                DefinitionWork::Solving(constraints) => constraints.resolved_applications(),
                DefinitionWork::Stopped(applications) => applications,
                _ => ApplicationTypes::new(),
            };
            let previous = std::mem::replace(&mut checker.diagnostic_applications, applications);
            let result = checker.infer_expr(expr, None, cursor);
            checker.diagnostic_applications = previous;
            result.and(Err(CheckError::CannotInferDefinition {
                name: name.into(),
                cursor,
            }))
        });
        match result {
            Ok(expr) => self.bindings[id.0].state = State::Checked(expr),
            Err(error) => self.fail_module_binding(id, &error),
        }
    }

    fn fail_module_binding(&mut self, id: ValueId, error: &CheckError) {
        let failure = self.record_failure(self.bindings[id.0].scope.module, error);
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

    fn in_module_scope<T>(
        &mut self,
        id: ValueId,
        check: impl FnOnce(&mut Self) -> Result<T, CheckError>,
    ) -> Result<T, CheckError> {
        self.propagated_failure = None;
        let binding = &self.bindings[id.0];
        let previous_scope = std::mem::replace(&mut self.scope, binding.scope);
        let previous_definition = self.checking_definition.replace(Definition::Binding(id));
        let parameters = binding.parameters.iter().collect();
        let previous_parameters = std::mem::replace(&mut self.type_parameters, parameters);
        let result = check(self);
        self.scope = previous_scope;
        self.checking_definition = previous_definition;
        self.type_parameters = previous_parameters;
        result
    }

    fn local_id(&self, name: &syntax::Identifier) -> ValueId {
        let ValueTarget::Binding(id) = self.value_targets[&ptr::from_ref(name)] else {
            unreachable!("a local declaration has a binding target");
        };
        id
    }

    fn binding(&self, id: ValueId) -> Option<&Binding<'a, 's>> {
        self.bindings
            .get(id.0)
            .or_else(|| self.local_bindings.get(&id))
    }

    fn binding_mut(&mut self, id: ValueId) -> &mut Binding<'a, 's> {
        self.bindings
            .get_mut(id.0)
            .or_else(|| self.local_bindings.get_mut(&id))
            .expect("a resolved binding is in scope")
    }

    fn propagate_failure(&mut self, failure: usize) -> CheckError {
        self.propagated_failure = Some(failure);
        self.errors[failure].error.clone()
    }

    fn record_failure(&mut self, module: usize, error: &CheckError) -> usize {
        let id = self
            .propagated_failure
            .filter(|&id| &self.errors[id].error == error)
            .unwrap_or_else(|| {
                let id = self.errors.len();
                self.errors.push(LibraryDiagnostic {
                    module,
                    error: error.clone(),
                });
                id
            });
        self.propagated_failure = Some(id);
        id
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
        if binding
            .parameters
            .iter()
            .any(|parameter| !parameter.bounds.is_empty())
        {
            let error = CheckError::Unsupported {
                construct: "generic bindings with contract bounds",
                cursor,
            };
            if is_module_binding {
                self.fail_module_binding(id, &error);
            }
            return Err(error);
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
                let scope = binding.scope;

                let type_parameters = binding
                    .enclosing_type_parameters
                    .iter()
                    .copied()
                    .chain(binding.parameters)
                    .collect();
                let definition_cursor = binding.name.cursor;
                let definition_name = binding.name.as_str();
                binding.state = State::Inferring;
                let previous_scope = std::mem::replace(&mut self.scope, scope);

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
                    Some(solution) => {
                        self.materialize_solution(expr, None, definition_cursor, solution)
                    }
                    None if is_module_binding => self
                        .infer_expr(expr, None, definition_cursor)
                        .and(Err(CheckError::CannotInferDefinition {
                            name: definition_name.into(),
                            cursor: definition_cursor,
                        })),
                    None => self.infer_expr(expr, None, definition_cursor),
                };
                self.scope = previous_scope;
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

    fn reference_binding(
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
        let result = self.infer_expr(
            expr,
            expected.or_else(|| (!contains_match_type(&ty)).then_some(&ty)),
            cursor,
        );
        self.binding_solution = previous;
        result
    }

    fn infer_expr(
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
            syntax::Expr::Member { base, name }
                if !self.value_targets.contains_key(&ptr::from_ref(&name.name)) =>
            {
                self.infer_member(base, name, expected, cursor)?
            }
            syntax::Expr::Name(name) | syntax::Expr::Member { name, .. } => {
                if name.type_arguments.is_some() {
                    let actual = self.infer_specialized_reference(name, expected, cursor)?;
                    self.check_expected(&actual.ty, expected, cursor)?;
                    return Ok(actual);
                }
                let id = match self.value_targets[&ptr::from_ref(&name.name)] {
                    ValueTarget::Binding(id) => id,
                    ValueTarget::Constructor(id, parameters) => {
                        if !parameters.is_empty() {
                            return Err(CheckError::Unsupported {
                                construct: "generic constructor references outside a call",
                                cursor,
                            });
                        }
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
                            if self
                                .binding(id)
                                .is_some_and(|binding| !binding.parameters.is_empty())
                            {
                                return Err(CheckError::Unsupported {
                                    construct: "generic value references without type arguments",
                                    cursor,
                                });
                            }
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
                let ty = self.resolve_annotation(ty)?;
                let expr = self.infer_expr(expr, Some(&ty), cursor)?;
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
                    && !self.value_targets.contains_key(&ptr::from_ref(&name.name))
                {
                    let actual = self.infer_member_call(base, name, arguments, expected, cursor)?;
                    self.check_expected(&actual.ty, expected, cursor)?;
                    return Ok(actual);
                }
                if let syntax::Expr::Name(name) | syntax::Expr::Member { name, .. } = callee
                    && let Some(&target) = self.value_targets.get(&ptr::from_ref(&name.name))
                {
                    let actual = match target {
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
                                name,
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
                let arguments = self.check_each(
                    parameters.iter().zip(arguments),
                    |checker, (expected, argument)| {
                        checker.infer_expr(argument, Some(expected), cursor)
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
            syntax::Expr::Tag(_) => {
                return Err(CheckError::Unsupported {
                    construct: "tag expressions",
                    cursor,
                });
            }
            syntax::Expr::Literal(_) => {
                return Err(CheckError::Unsupported {
                    construct: "string literals",
                    cursor,
                });
            }
        };
        self.check_expected(&actual.ty, expected, cursor)?;
        Ok(actual)
    }

    fn check_expected(
        &self,
        actual: &Type,
        expected: Option<&Type>,
        cursor: Option<Cursor>,
    ) -> Result<(), CheckError> {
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

    fn resolve_annotation(&self, ty: &syntax::Type) -> Result<Type, CheckError> {
        resolve_type_with(
            ty,
            &|name| {
                self.type_parameters
                    .iter()
                    .rposition(|parameter| parameter.name.as_str() == name)
            },
            self.scope,
            self.declarations,
        )
        .map_err(CheckError::Resolve)
    }

    fn check_each<T, U>(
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
            checker.infer_expr(result, expected, cursor)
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
                bindings,
            },
        })
    }

    fn with_local_bindings<T>(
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
                Binding {
                    name: &binding.name,
                    parameters: binding.parameters.as_deref().unwrap_or_default(),
                    enclosing_type_parameters: self.type_parameters.clone(),
                    scope: self.scope,

                    state: State::Pending(&binding.expr),
                },
            );
            ids.push(id);
        }

        let result = check(self);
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

        let mut parameter_types = self.lambda_annotations(lambda)?;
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
            return self.infer_expr(callee, None, cursor);
        };
        if lambda.parameters.len() != arguments.len() {
            return Err(CheckError::ArgumentCount {
                expected: lambda.parameters.len(),
                actual: arguments.len(),
                cursor,
            });
        }
        let mut parameter_types = self.lambda_annotations(lambda)?;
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

    fn lambda_annotations(&self, lambda: &syntax::Lambda) -> Result<Vec<Option<Type>>, CheckError> {
        lambda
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
            .collect()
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
        let body = self.check_parameter_scope(
            &lambda.parameters,
            &parameters,
            &mut parameter_types,
            |checker| checker.infer_expr(&lambda.body, expected_result, cursor),
        )?;
        let result = expected_result.unwrap_or(&body.ty).clone();
        Ok(TypedExpr {
            ty: Type::Function {
                parameters: parameter_types
                    .into_iter()
                    .map(|ty| ty.expect("each lambda parameter has a type"))
                    .collect(),
                result: Box::new(result),
            },
            kind: ExprKind::Lambda {
                parameters,
                body: Box::new(body),
            },
        })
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
                checker.infer_expr(item, Some(element), cursor)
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
            checker.infer_expr(item, None, cursor)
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

    fn describe(&self, ty: &Type) -> String {
        let list = |types: &[Type], delimiter| {
            types
                .iter()
                .map(|ty| self.describe(ty))
                .collect::<Vec<_>>()
                .join(delimiter)
        };
        match ty {
            Type::Named { target, arguments } => {
                let name = match target {
                    TypeTarget::Declaration(id) => self.declarations[id.0].name.to_string(),
                    TypeTarget::Parameter(index) => format!("type parameter {}", index + 1),
                };
                if arguments.is_empty() {
                    name
                } else {
                    format!("{name}<{}>", list(arguments, ", "))
                }
            }
            Type::Array(item) => format!("*{}", self.describe(item)),
            Type::Function { parameters, result } => {
                format!("[{}] {}", list(parameters, ", "), self.describe(result))
            }
            Type::Union(items) if items.is_empty() => "!".into(),
            Type::Union(items) => list(items, " | "),
            Type::Match(ty) => self.describe(ty.upper()),
        }
    }
}

fn contains_match_type(ty: &Type) -> bool {
    match ty {
        Type::Match(_) => true,
        Type::Array(element) => contains_match_type(element),
        Type::Named { arguments, .. } | Type::Union(arguments) => {
            arguments.iter().any(contains_match_type)
        }
        Type::Function { parameters, result } => {
            parameters.iter().any(contains_match_type) || contains_match_type(result)
        }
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

fn expression_cursor(expr: &syntax::Expr) -> Option<Cursor> {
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

fn collect_alternatives(alternatives: &mut Vec<Type>, ty: Type) {
    if let Type::Union(items) = ty {
        for item in items {
            collect_alternatives(alternatives, item);
        }
    } else if !alternatives.iter().any(|existing| same_type(existing, &ty)) {
        alternatives.push(ty);
    }
}

fn upper_bound(ty: &Type) -> &Type {
    match ty {
        Type::Match(ty) => upper_bound(ty.upper()),
        _ => ty,
    }
}

fn is_assignable(actual: &Type, expected: &Type) -> bool {
    match (actual, expected) {
        (Type::Union(items), _) => items.iter().all(|item| is_assignable(item, expected)),
        (Type::Match(actual_match), Type::Union(items)) => {
            is_assignable(actual_match.upper(), expected)
                || items.iter().any(|item| is_assignable(actual, item))
        }
        (_, Type::Union(items)) => items.iter().any(|item| is_assignable(actual, item)),
        (Type::Match(actual), Type::Match(expected)) if actual == expected => true,
        (Type::Match(actual), _) => is_assignable(actual.upper(), expected),
        _ => same_type(actual, expected),
    }
}

fn same_type(left: &Type, right: &Type) -> bool {
    match (left, right) {
        (Type::Union(_), _) | (_, Type::Union(_)) => {
            is_assignable(left, right) && is_assignable(right, left)
        }
        (Type::Match(left), Type::Match(right)) => left == right,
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
            CheckedBindingBody::Definition(TypedExpr {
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
                            }],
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
        let CheckedBindingBody::Definition(TypedExpr {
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
    fn deferred_declarations_are_reported_without_checking_their_contents() {
        for (source, expected) in [
            ("module ui { bad = missing }", "module declarations"),
            ("module ui", "module declarations"),
            ("contract drawing: Canvas", "contracts"),
            ("impl Panel: drawing = missing", "contract implementations"),
            ("alias Card = Panel", "aliases"),
        ] {
            let module = parse_from_str(source).unwrap();
            assert!(matches!(
                check_bindings(&module),
                Err(CheckError::Resolve(ResolveError::Unsupported { construct, cursor: Some(_) }))
                    if construct == expected
            ));
        }
    }

    #[test]
    fn tags_are_reported_before_resolving_their_arguments() {
        let source = "panel = <Panel width=(missing)/>";
        let module = parse_from_str(source).unwrap();
        assert_eq!(
            check_bindings(&module),
            Err(CheckError::Unsupported {
                construct: "tag expressions",
                cursor: Some(Cursor::default().advanced("panel = <".chars())),
            }),
        );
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
            CheckedBindingBody::Definition(TypedExpr {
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
                    ],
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
            vec![CheckedBinding {
                name: "id".into(),
                body: CheckedBindingBody::Definition(TypedExpr {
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
            CheckedBindingBody::Definition(TypedExpr {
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
    fn a_library_keeps_type_identity_and_binding_ranges_separate_between_modules() {
        let source = "type Item: {} item: Item
            use<T>: [T] T
            value = use(item)";
        let modules = [
            parse_from_str(source).unwrap(),
            parse_from_str(source).unwrap(),
        ];
        let library = check_library(&modules).unwrap();
        let first = library.module_bindings(0).unwrap();
        let second = library.module_bindings(1).unwrap();
        assert_eq!(first[2].ty(), first[0].ty());
        assert_eq!(second[2].ty(), second[0].ty());
        assert_ne!(first[0].ty(), second[0].ty());
        assert_eq!(library.module_bindings(2), None);
    }

    #[test]
    fn identical_failures_of_separate_modules_keep_their_source_origins() {
        let source = "type Item: {} item: Item broken = item() dependent = broken";
        let modules = [
            parse_from_str(source).unwrap(),
            parse_from_str(source).unwrap(),
        ];
        let errors = check_library(&modules).unwrap_err();
        assert_eq!(errors.len(), 2);
        assert_eq!(errors[0].module, 0);
        assert_eq!(errors[1].module, 1);
        assert_eq!(errors[0].error, errors[1].error);
        assert!(matches!(errors[0].error, CheckError::NotCallable { .. }));
    }

    #[test]
    fn a_name_in_another_module_is_not_visible_implicitly() {
        let modules = [
            parse_from_str("type A: {} shared: A").unwrap(),
            parse_from_str("value = shared").unwrap(),
        ];
        assert!(matches!(
            check_library(&modules).unwrap_err().as_slice(),
            [LibraryDiagnostic {
                module: 1,
                error: CheckError::Resolve(ResolveError::UnknownValue { name, .. })
            }] if name.as_ref() == "shared"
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
        let errors = check_bindings_all(&module).unwrap_err();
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
        let errors = check_bindings_all(&module).unwrap_err();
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
            "module unavailable {}
             type A: {} a: A
             imported = unavailable.value
             declared: unavailable.A
             bad = a()",
        )
        .unwrap();
        let errors = check_bindings_all(&module).unwrap_err();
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
        let errors = check_bindings_all(&module).unwrap_err();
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
        let errors = check_bindings_all(&module).unwrap_err();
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
        let errors = check_bindings_all(&module).unwrap_err();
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
            let checked = check_bindings_all(&module).unwrap();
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
        let errors = check_bindings_all(&module).unwrap_err();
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
        let checked = check_bindings_all(&module).unwrap();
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
        let checked = check_bindings_all(&module).unwrap();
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
        let checked = check_bindings_all(&module).unwrap();
        assert_eq!(checked.bindings[4].ty(), checked.bindings[0].ty());
        assert_eq!(checked.bindings[5].ty(), checked.bindings[1].ty());
    }

    #[test]
    fn a_definition_that_would_require_an_infinite_type_stays_unresolved() {
        let module = parse_from_str("type Item: {} f = [x: Item] f").unwrap();
        let errors = check_bindings_all(&module).unwrap_err();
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
            let errors = check_bindings_all(&module).unwrap_err();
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
        let checked = check_bindings_all(&module).unwrap();
        assert_eq!(checked.bindings[1].ty(), checked.bindings[0].ty());
        assert_eq!(checked.warnings.len(), 1);
    }
}
