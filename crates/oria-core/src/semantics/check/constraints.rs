use super::branch::MatchCoverage;
use super::generic::has_parameter;
use super::inference::intersect;
use super::members::constructed_type;
use super::{
    CheckError, Checker, MatchType, MemberState, State, Type, TypeBody, TypeTarget, ValueId,
    ValueTarget, collect_alternatives, contains_match_type, is_assignable, same_type,
    unresolved_cycle, upper_bound,
};
use crate::semantics::TypeId;
use crate::syntax::{Attributed, BindingDefinition, Expr, Identifier, Lambda, NameReference};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    ptr,
    rc::Rc,
};

type TermId = usize;

#[derive(Clone, Copy)]
enum ExprUse {
    Value,
    Callee,
    Expected,
}

impl ExprUse {
    fn for_result(self) -> Self {
        match self {
            Self::Callee => Self::Value,
            usage => usage,
        }
    }
}

#[derive(Clone)]
enum Term {
    Variable,
    Link(TermId),
    Named(TypeTarget, Vec<TermId>),
    Array(TermId),
    Function(Vec<TermId>, TermId),
    Union(Vec<TermId>),
    Pending(Vec<TermId>),
    Match {
        ty: Box<MatchType>,
        arguments: Option<Vec<Option<TermId>>>,
    },
}

#[derive(Clone, Copy)]
struct Requirement {
    actual: TermId,
    expected: TermId,
    expression: Option<*const Expr>,
}

#[derive(Clone)]
enum Operation<'expr> {
    Constructor(
        TypeId,
        &'expr [crate::syntax::TypeParameter],
        &'expr NameReference,
        bool,
    ),
    Definition {
        id: ValueId,
        reference: &'expr NameReference,
        called: bool,
    },
    Projection(Projection),
    Branch(&'expr [Lambda], ExprUse),
    Project {
        coverage: Option<Box<MatchCoverage>>,
        present: Vec<bool>,
    },
    Local {
        id: ValueId,
        plan: Box<Constraints<'expr>>,
        probe: Option<Box<ConstraintWork<'expr>>>,
        capture_types: HashSet<TermId>,
        root: TermId,
        type_parameters: Vec<&'expr crate::syntax::TypeParameter>,
        captures_bound: bool,
        enclosing: usize,
    },
    Member(&'expr NameReference, bool),
    Call(&'expr [Expr]),
}

#[derive(Clone)]
struct PendingOperation<'expr> {
    result: TermId,
    operation: Operation<'expr>,
}

#[derive(Clone)]
struct LocalScheme {
    enclosing: usize,
    parameters: usize,
}

enum RequirementState {
    Satisfied,
    Pending,
    Conflict,
}

pub(super) enum SolveStep {
    Solved(BindingSolution),
    Pending { changed: bool },
    Conflict,
    Unsupported,
}

#[derive(Default)]
struct Bounds {
    lower: Vec<Type>,
    upper: Vec<Type>,
}

#[derive(Clone, Default)]
struct Constraints<'expr> {
    terms: Vec<Term>,
    defer_definitions: bool,
    projections: HashMap<Projection, TermId>,
    projection_sources: HashMap<TermId, Projection>,
    projection_arguments: Vec<Vec<TermId>>,
    frozen_terms: usize,
    equalities: Vec<(TermId, TermId)>,
    requirements: Vec<Requirement>,
    expected: HashMap<*const Expr, Type>,
    local_values: HashMap<ValueId, TermId>,
    scope_parameters: Vec<TermId>,
    lambda_parameters: HashMap<*const Lambda, Vec<TermId>>,
    local_schemes: HashMap<ValueId, LocalScheme>,
    local_references: Vec<(ValueId, &'expr Identifier)>,
    local_signatures: HashMap<ValueId, Rc<Signature>>,
    enclosing_signatures: HashMap<ValueId, Rc<Signature>>,
    local_solutions: HashMap<ValueId, BindingSolution>,
    array_items: BTreeMap<TermId, Vec<TermId>>,
    applications: HashMap<*const Identifier, Vec<TermId>>,
    pending_matches: Vec<TermId>,
    pending_operations: Vec<PendingOperation<'expr>>,
    dependency_error: Option<CheckError>,
}

struct ScopeStart {
    terms: usize,
    equalities: usize,
    requirements: usize,
    matches: usize,
    operations: usize,
}

#[derive(Clone)]
pub(super) struct BindingSolution {
    pub(super) ty: Type,
    pub(super) applications: HashMap<*const Identifier, Vec<Type>>,
    pub(super) expected: HashMap<*const Expr, Type>,
    pub(super) lambda_parameters: HashMap<*const Lambda, Vec<Type>>,
    locals: Option<Rc<HashMap<ValueId, BindingSolution>>>,
}

impl BindingSolution {
    pub(super) fn local(&self, id: ValueId) -> Option<&BindingSolution> {
        self.locals.as_ref()?.get(&id)
    }
}

#[derive(Clone)]
pub(super) struct ConstraintWork<'a> {
    constraints: Constraints<'a>,
    root: TermId,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct DefinitionTerm {
    binding: ValueId,
    term: TermId,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Projection {
    source: DefinitionTerm,
    scope: ValueId,
    arguments: Option<usize>,
}

#[derive(Clone, PartialEq, Eq)]
enum SignatureTerm {
    Known(Type),
    Alias {
        source: DefinitionTerm,
        scope: ValueId,
    },
    Array(TermId),
    Function(Vec<TermId>, TermId),
    Named(TypeTarget, Vec<TermId>),
    Union(Vec<TermId>),
}

#[derive(PartialEq, Eq)]
pub(super) struct Signature {
    root: TermId,
    pub(super) known: Option<Type>,
    terms: HashMap<TermId, SignatureTerm>,
    nested: HashMap<ValueId, Rc<Signature>>,
}

impl Signature {
    fn nested(&self, id: ValueId) -> Option<&Signature> {
        self.nested
            .get(&id)
            .map(Rc::as_ref)
            .or_else(|| self.nested.values().find_map(|child| child.nested(id)))
    }
}

impl<'a> ConstraintWork<'a> {
    pub(super) fn step(&mut self, checker: &mut Checker<'a, '_>) -> Result<SolveStep, CheckError> {
        self.constraints.step(checker, self.root)
    }

    pub(super) fn constructor_parameters(&self) -> Option<Vec<Type>> {
        self.constraints
            .branch_inputs(&self.constraints.scope_parameters)
    }

    pub(super) fn local_signature(&self, id: ValueId) -> Option<&Rc<Signature>> {
        self.constraints.local_signatures.get(&id)
    }

    pub(super) fn signature(&self, binding: ValueId) -> Signature {
        self.constraints.signature(binding, self.root)
    }

    pub(super) fn stalled_local_cycle(&self) -> Option<CheckError> {
        let mut roots = Vec::new();
        let mut dependencies = HashMap::new();
        let mut plans = vec![&self.constraints];
        while let Some(constraints) = plans.pop() {
            for operation in &constraints.pending_operations {
                let Operation::Local { id, plan, .. } = &operation.operation else {
                    continue;
                };
                if constraints
                    .local_signatures
                    .get(id)
                    .is_some_and(|signature| signature.known.is_none())
                {
                    roots.push(*id);
                    dependencies.insert(*id, plan.local_references.as_slice());
                }
                plans.push(plan);
            }
        }
        let (_, reference) = unresolved_cycle(roots, |id| dependencies.get(&id).copied())?;
        Some(CheckError::CannotInferCycle {
            name: reference.as_str().into(),
            cursor: reference.cursor,
        })
    }
}

impl Constraints<'_> {
    fn signature(&self, binding: ValueId, root: TermId) -> Signature {
        let mut signature = Signature {
            root,
            known: self.concrete_type(root),
            terms: HashMap::new(),
            nested: self.local_signatures.clone(),
        };
        let mut pending = vec![root];
        while let Some(term) = pending.pop() {
            if signature.terms.contains_key(&term) {
                continue;
            }
            let mut representative = term;
            let source = loop {
                if let Some(&source) = self.projection_sources.get(&representative) {
                    break Some(source);
                }
                match self.terms[representative] {
                    Term::Link(next) => representative = next,
                    _ => break None,
                }
            };
            let shape = if let Some(projection) = source {
                // An instantiated projection uses its caller's type-argument slots.
                // Its foreign signature is only meaningful here once substituted.
                if projection.arguments.is_some() {
                    let Some(ty) = self.concrete_type(term) else {
                        continue;
                    };
                    SignatureTerm::Known(ty)
                } else {
                    SignatureTerm::Alias {
                        source: projection.source,
                        scope: projection.scope,
                    }
                }
            } else if representative != term {
                pending.push(representative);
                SignatureTerm::Alias {
                    source: DefinitionTerm {
                        binding,
                        term: representative,
                    },
                    scope: binding,
                }
            } else {
                match &self.terms[term] {
                    Term::Array(element) => {
                        pending.push(*element);
                        SignatureTerm::Array(*element)
                    }
                    Term::Function(parameters, result) => {
                        pending.extend(parameters);
                        pending.push(*result);
                        SignatureTerm::Function(parameters.clone(), *result)
                    }
                    Term::Named(target, arguments) => {
                        pending.extend(arguments);
                        SignatureTerm::Named(*target, arguments.clone())
                    }
                    Term::Union(arms) => {
                        pending.extend(arms);
                        SignatureTerm::Union(arms.clone())
                    }
                    Term::Match {
                        ty,
                        arguments: None,
                    } => SignatureTerm::Known(Type::Match(ty.clone())),
                    _ => continue,
                }
            };
            signature.terms.insert(term, shape);
        }
        signature
    }
}

impl<'a, 's> Checker<'a, 's> {
    pub(super) fn prepare_type_constraints(
        &mut self,
        owner: TypeId,
        body: TypeBody<'a, 's>,
    ) -> Result<Option<ConstraintWork<'a>>, CheckError> {
        let parameters: Vec<_> = body
            .constructor
            .iter()
            .map(|parameter| self.local_id(&parameter.item.name))
            .collect();
        let annotations = self.constructor_parameter_types(body)?;
        let mut constraints = Constraints {
            defer_definitions: true,
            ..Constraints::default()
        };
        for (&id, annotation) in parameters.iter().zip(&annotations) {
            let term = if let Some(ty) = annotation {
                let Some(term) = constraints.type_term(ty, None) else {
                    return Ok(None);
                };
                term
            } else {
                constraints.term(Term::Variable)
            };
            constraints.local_values.insert(id, term);
            constraints.scope_parameters.push(term);
        }
        let collected = constraints.collect_bindings(self, body.bindings);
        if let Some(error) = constraints.dependency_error {
            return Err(error);
        }
        if collected.is_none() {
            return Ok(None);
        }
        let output = constructed_type(owner, body.type_parameters.len());
        let result = constraints
            .type_term(&output, None)
            .expect("a constructor result is representable");
        let root = constraints.term(Term::Function(constraints.scope_parameters.clone(), result));
        Ok(Some(ConstraintWork { constraints, root }))
    }

    pub(super) fn prepare_definition_constraints(
        &mut self,
        expr: &'a Expr,
    ) -> Result<Option<ConstraintWork<'a>>, CheckError> {
        let mut constraints = Constraints {
            defer_definitions: true,
            ..Constraints::default()
        };
        let root = constraints.expression(self, expr, ExprUse::Value);
        if let Some(error) = constraints.dependency_error {
            return Err(error);
        }
        Ok(root.map(|root| ConstraintWork { constraints, root }))
    }

    pub(super) fn solve_call_type_arguments(
        &mut self,
        reference: &NameReference,
        signature: &Type,
        fixed: &[Type],
        explicit: &[Option<Type>],
        arguments: &'a [Expr],
        expected: Option<&Type>,
    ) -> Result<Option<Vec<Type>>, CheckError> {
        if !self.parameter_requirements.is_empty() {
            return Ok(None);
        }
        let mut constraints = Constraints::default();
        let key = ptr::from_ref(&reference.name);
        let Some(callee) = constraints.application(key, signature, fixed, explicit) else {
            return Ok(None);
        };
        let root = constraints.call(self, callee, arguments);
        if let Some(error) = constraints.dependency_error {
            return Err(error);
        }
        let Some(root) = root else { return Ok(None) };
        constraints.solve_application(self, key, root, expected)
    }

    pub(super) fn solve_reference_type_arguments(
        &mut self,
        reference: &NameReference,
        signature: &Type,
        fixed: &[Type],
        explicit: &[Option<Type>],
        expected: &Type,
    ) -> Result<Option<Vec<Type>>, CheckError> {
        let mut constraints = Constraints::default();
        let key = ptr::from_ref(&reference.name);
        let Some(root) = constraints.application(key, signature, fixed, explicit) else {
            return Ok(None);
        };
        constraints.solve_application(self, key, root, Some(expected))
    }
}

impl<'expr> Constraints<'expr> {
    fn solve_application(
        mut self,
        checker: &mut Checker<'expr, '_>,
        key: *const Identifier,
        root: TermId,
        expected: Option<&Type>,
    ) -> Result<Option<Vec<Type>>, CheckError> {
        if let Some(expected) = expected {
            let Some(expected) = self.type_term(expected, None) else {
                return Ok(None);
            };
            self.requirements.push(Requirement {
                actual: root,
                expected,
                expression: None,
            });
        }
        Ok(match self.finish(checker, root)? {
            SolveStep::Solved(mut solution) => solution.applications.remove(&key),
            SolveStep::Pending { .. } => self
                .applications
                .get(&key)
                .and_then(|arguments| arguments.iter().map(|&id| self.concrete_type(id)).collect()),
            SolveStep::Conflict | SolveStep::Unsupported => None,
        })
    }

    fn expression(
        &mut self,
        checker: &mut Checker<'expr, '_>,
        expr: &'expr Expr,
        usage: ExprUse,
    ) -> Option<TermId> {
        match expr {
            Expr::Name(reference) => {
                self.reference(checker, reference, matches!(usage, ExprUse::Callee))
            }
            Expr::Member { base, name } => {
                let receiver = self.expression(checker, base, ExprUse::Value)?;
                let called = matches!(usage, ExprUse::Callee);
                if self.member_ready(checker, receiver, name) {
                    self.member(checker, receiver, name, called)
                } else {
                    Some(self.defer(vec![receiver], Operation::Member(name, called)))
                }
            }
            Expr::Body(body) => {
                self.collect_bindings(checker, body.bindings.as_deref().unwrap_or_default())?;
                self.expression(checker, &body.result, usage)
            }
            Expr::Lambda(lambda) => {
                let mut parameters = Vec::new();
                for parameter in &lambda.parameters {
                    let parameter = &parameter.item;
                    let ty = if let Some(ty) = &parameter.ty {
                        self.type_term(&checker.resolve_annotation(ty).ok()?, None)?
                    } else {
                        self.term(Term::Variable)
                    };
                    self.local_values
                        .insert(checker.local_id(&parameter.name), ty);
                    parameters.push(ty);
                }
                let result = self.expression(checker, &lambda.body, usage.for_result())?;
                self.lambda_parameters
                    .insert(ptr::from_ref(lambda), parameters.clone());
                Some(self.term(Term::Function(parameters, result)))
            }
            Expr::Call { callee, arguments } => {
                let callee = self.expression(checker, callee, ExprUse::Callee)?;
                self.call(checker, callee, arguments)
            }
            Expr::Match {
                arguments,
                branches,
            } => self.match_expression(checker, arguments, branches, usage.for_result()),
            Expr::Array(items) if !items.is_empty() || matches!(usage, ExprUse::Expected) => {
                self.array(checker, items, usage.for_result())
            }
            Expr::Ascribed { expr, ty } => {
                let expected = self.type_term(&checker.resolve_annotation(ty).ok()?, None)?;
                let actual = self.expression(checker, expr, ExprUse::Expected)?;
                self.requirements.push(Requirement {
                    actual,
                    expected,
                    expression: Some(ptr::from_ref(expr.as_ref())),
                });
                Some(expected)
            }
            _ => None,
        }
    }

    fn collect_bindings(
        &mut self,
        checker: &mut Checker<'expr, '_>,
        bindings: &'expr [Attributed<BindingDefinition>],
    ) -> Option<()> {
        for binding in bindings {
            let binding = &binding.item;
            let id = checker.local_id(&binding.name);
            self.local_schemes.insert(
                id,
                LocalScheme {
                    enclosing: checker.type_parameters.len(),
                    parameters: binding.parameters.as_ref().map_or(0, Vec::len),
                },
            );
        }
        for binding in bindings {
            self.collect_local_definition(checker, &binding.item)?;
        }
        Some(())
    }

    fn match_expression(
        &mut self,
        checker: &mut Checker<'expr, '_>,
        arguments: &'expr [Expr],
        branches: &'expr [Lambda],
        usage: ExprUse,
    ) -> Option<TermId> {
        let terms = arguments
            .iter()
            .map(|argument| self.expression(checker, argument, ExprUse::Value))
            .collect::<Option<Vec<_>>>()?;
        if let Some(inputs) = self.branch_inputs(&terms) {
            return self.collect_branch_results(checker, &inputs, branches, usage);
        }
        Some(self.defer(terms, Operation::Branch(branches, usage)))
    }

    fn branch_inputs(&self, terms: &[TermId]) -> Option<Vec<Type>> {
        terms.iter().map(|&term| self.concrete_type(term)).collect()
    }

    fn collect_branch_results(
        &mut self,
        checker: &mut Checker<'expr, '_>,
        inputs: &[Type],
        branches: &'expr [Lambda],
        usage: ExprUse,
    ) -> Option<TermId> {
        let patterns = branches
            .iter()
            .map(|branch| {
                if branch.parameters.len() != inputs.len() {
                    return None;
                }
                checker.lambda_annotations(branch).ok()
            })
            .collect::<Option<Vec<_>>>()?;
        let mut results = Vec::new();
        let mut coverage = MatchCoverage::new(inputs.to_vec());
        for (branch, pattern) in branches.iter().zip(patterns) {
            let Some(parameters) = coverage.select(pattern) else {
                results.push(None);
                continue;
            };
            for (parameter, ty) in branch.parameters.iter().zip(parameters) {
                let term = self.type_term(&ty, None)?;
                self.local_values
                    .insert(checker.local_id(&parameter.item.name), term);
            }
            results.push(Some(self.expression(checker, &branch.body, usage)?));
        }
        if !coverage.exhaustive() {
            return None;
        }
        if coverage.deferred() {
            let present = results.iter().map(Option::is_some).collect();
            return Some(self.defer(
                results.into_iter().flatten().collect(),
                Operation::Project {
                    coverage: Some(Box::new(coverage)),
                    present,
                },
            ));
        }
        let alternatives: Vec<_> = results.into_iter().flatten().collect();
        match alternatives.as_slice() {
            [result] => Some(*result),
            _ => Some(self.term(Term::Union(alternatives))),
        }
    }

    fn resolve_operations(&mut self, checker: &mut Checker<'expr, '_>) -> Option<bool> {
        let mut changed = false;
        for mut pending in std::mem::take(&mut self.pending_operations) {
            let Term::Pending(terms) = &self.terms[pending.result] else {
                unreachable!("an operation awaiting input types has a pending result");
            };
            let result = match &mut pending.operation {
                Operation::Constructor(owner, parameters, reference, called) => {
                    if self.constructor_ready(checker, *owner) {
                        Some(self.constructor(checker, *owner, parameters, reference, *called)?)
                    } else {
                        None
                    }
                }
                Operation::Definition {
                    id,
                    reference,
                    called,
                } => self.definition_reference(checker, *id, reference, *called)?,
                Operation::Projection(source) => {
                    self.resolve_projection(checker, *source, pending.result)?
                }
                Operation::Branch(branches, usage) => match self.branch_inputs(terms) {
                    Some(inputs) => {
                        Some(self.collect_branch_results(checker, &inputs, branches, *usage)?)
                    }
                    None => None,
                },
                Operation::Project { coverage, present } => {
                    if let Some(types) = self.branch_inputs(terms) {
                        let mut types = types.into_iter();
                        let results = present
                            .iter()
                            .map(|&present| if present { types.next() } else { None })
                            .collect();
                        let ty = coverage
                            .take()
                            .expect("a pending projection has coverage")
                            .result(results);
                        Some(self.type_term(&ty, None)?)
                    } else {
                        None
                    }
                }
                Operation::Local {
                    id,
                    plan,
                    probe,
                    capture_types,
                    root,
                    type_parameters,
                    captures_bound,
                    enclosing,
                } => {
                    if !*captures_bound {
                        let Some(captures) = self.branch_inputs(terms) else {
                            if let Some(work) = probe.as_mut() {
                                self.share_local_signatures(&mut work.constraints);
                                std::mem::swap(&mut checker.type_parameters, type_parameters);
                                let previous_failure = checker.propagated_failure;
                                let step = work.step(checker);
                                checker.propagated_failure = previous_failure;
                                std::mem::swap(&mut checker.type_parameters, type_parameters);
                                if let Ok(SolveStep::Pending { .. } | SolveStep::Solved(_)) = &step
                                {
                                    changed |=
                                        matches!(step, Ok(SolveStep::Pending { changed: true }));
                                    let inferred: Vec<_> = terms
                                        .iter()
                                        .copied()
                                        .filter(|term| !capture_types.contains(term))
                                        .filter_map(|term| {
                                            Some((term, work.constraints.concrete_type(term)?))
                                        })
                                        .collect();
                                    for (actual, inferred) in inferred {
                                        capture_types.insert(actual);
                                        if !has_parameter(&inferred, *enclosing)
                                            && let Some(expected) = self.type_term(&inferred, None)
                                        {
                                            self.requirements.push(Requirement {
                                                actual,
                                                expected,
                                                expression: None,
                                            });
                                            changed = true;
                                        }
                                    }
                                }
                                if !matches!(step, Ok(SolveStep::Pending { .. })) {
                                    *probe = None;
                                }
                            }
                            self.pending_operations.push(pending);
                            continue;
                        };
                        for (&captured, ty) in terms.iter().zip(captures) {
                            let term = plan.type_term(&ty, None)?;
                            plan.terms[captured] = Term::Link(term);
                        }
                        *captures_bound = true;
                        changed = true;
                    }
                    *probe = None;
                    self.share_local_signatures(plan);
                    std::mem::swap(&mut checker.type_parameters, type_parameters);
                    let step = plan.step(checker, *root);
                    std::mem::swap(&mut checker.type_parameters, type_parameters);
                    if matches!(
                        step,
                        Ok(SolveStep::Pending { changed: true } | SolveStep::Solved(_))
                    ) {
                        let signature = plan.signature(*id, *root);
                        if self
                            .local_signatures
                            .get(id)
                            .is_none_or(|old| **old != signature)
                        {
                            self.local_signatures.insert(*id, Rc::new(signature));
                            changed = true;
                        }
                    }
                    match step {
                        Ok(SolveStep::Solved(solution)) => {
                            let term = self.type_term(&solution.ty, None)?;
                            self.local_solutions.insert(*id, solution);
                            Some(term)
                        }
                        Ok(SolveStep::Pending { changed: progress }) => {
                            changed |= progress;
                            None
                        }
                        Ok(SolveStep::Conflict | SolveStep::Unsupported) => return None,
                        Err(error) => {
                            self.dependency_error = Some(error);
                            return None;
                        }
                    }
                }
                Operation::Member(name, called) => {
                    let receiver = terms[0];
                    if self.member_ready(checker, receiver, name) {
                        Some(self.member(checker, receiver, name, *called)?)
                    } else {
                        None
                    }
                }
                Operation::Call(arguments) => {
                    let (&callee, actual) = terms.split_first().expect("a call has a callee");
                    let callee = self.representative(callee);
                    if self.awaiting_type(callee) {
                        None
                    } else {
                        let actual = actual.to_vec();
                        Some(self.apply_call(callee, &actual, arguments)?)
                    }
                }
            };
            if let Some(result) = result {
                self.terms[pending.result] = Term::Link(result);
                changed = true;
            } else {
                self.pending_operations.push(pending);
            }
        }
        Some(changed)
    }

    fn share_local_signatures(&self, plan: &mut Constraints<'expr>) {
        plan.enclosing_signatures.clear();
        plan.enclosing_signatures.extend(
            self.enclosing_signatures
                .iter()
                .chain(&self.local_signatures)
                .map(|(&id, signature)| (id, Rc::clone(signature))),
        );
    }

    fn definition_reference(
        &mut self,
        checker: &mut Checker<'expr, '_>,
        id: ValueId,
        reference: &'expr NameReference,
        called: bool,
    ) -> Option<Option<TermId>> {
        let (enclosing, count, known) = if let Some(scheme) = self.local_schemes.get(&id) {
            (scheme.enclosing, scheme.parameters, None)
        } else {
            let binding = &checker.bindings[id.0];
            let known = match &binding.state {
                State::Declared(ty) => Some(ty),
                State::Checked(expr) => Some(&expr.ty),
                State::Failed(failure) => {
                    self.dependency_error = Some(checker.propagate_failure(*failure));
                    return None;
                }
                _ => None,
            };
            (0, binding.parameters.len(), known)
        };
        let published = self.published_signature(checker, id);
        let root = published.map(|signature| signature.root);
        let known = known
            .or_else(|| published.and_then(|signature| signature.known.as_ref()))
            .cloned();
        if known.is_none() && root.is_none() {
            return Some(None);
        }

        let fixed: Vec<_> = (0..enclosing)
            .map(|index| self.term(Term::Named(TypeTarget::Parameter(index), vec![])))
            .collect();
        if let Some(ty) = known {
            return self
                .reference_type(checker, reference, &ty, fixed, count, called)
                .map(Some);
        }
        let root = root.expect("the definition has published a partial signature");
        let explicit = self.reference_arguments(checker, reference, count, called)?;
        let source = DefinitionTerm {
            binding: id,
            term: root,
        };
        self.project_reference(reference, source, fixed, &explicit)
            .map(Some)
    }

    fn project_reference(
        &mut self,
        reference: &NameReference,
        source: DefinitionTerm,
        fixed: Vec<TermId>,
        explicit: &[Option<Type>],
    ) -> Option<TermId> {
        let supplied = self.type_argument_terms(explicit)?;
        let arguments = if fixed.is_empty() && supplied.is_empty() {
            None
        } else {
            let index = self.projection_arguments.len();
            self.projection_arguments
                .push(fixed.into_iter().chain(supplied.iter().copied()).collect());
            if !supplied.is_empty() {
                self.applications
                    .insert(ptr::from_ref(&reference.name), supplied);
            }
            Some(index)
        };
        Some(self.projection(Projection {
            source,
            scope: source.binding,
            arguments,
        }))
    }

    fn published_signature<'s>(
        &'s self,
        checker: &'s Checker<'expr, '_>,
        id: ValueId,
    ) -> Option<&'s Signature> {
        self.local_signatures
            .get(&id)
            .or_else(|| self.enclosing_signatures.get(&id))
            .map(Rc::as_ref)
            .or_else(|| checker.signatures.get(id.0)?.as_ref())
            .or_else(|| {
                checker
                    .type_signatures
                    .get(&id)
                    .map(|(_, signature)| signature.as_ref())
            })
    }

    fn projection(&mut self, projection: Projection) -> TermId {
        if let Some(&term) = self.projections.get(&projection) {
            return term;
        }
        let term = self.defer(vec![], Operation::Projection(projection));
        self.projections.insert(projection, term);
        self.projection_sources.insert(term, projection);
        term
    }

    fn resolve_projection(
        &mut self,
        checker: &mut Checker<'expr, '_>,
        projection: Projection,
        result: TermId,
    ) -> Option<Option<TermId>> {
        let mut source = projection.source;
        let mut scope = projection.scope;
        let mut arguments = projection.arguments;
        let mut aliases = HashSet::new();
        let shape = loop {
            if let Some(binding) = checker.bindings.get(source.binding.0)
                && let State::Failed(failure) = binding.state
            {
                self.dependency_error = Some(checker.propagate_failure(failure));
                return None;
            }
            if let Some((owner, _)) = checker.type_signatures.get(&source.binding)
                && let Some(MemberState::Failed(failure)) = checker.members[owner.0]
            {
                self.dependency_error = Some(checker.propagate_failure(failure));
                return None;
            }
            let signature =
                if let Some(signature) = self.published_signature(checker, source.binding) {
                    scope = source.binding;
                    Some(signature)
                } else {
                    self.published_signature(checker, scope)
                        .and_then(|signature| signature.nested(source.binding))
                };
            let Some(term) = signature.and_then(|signature| signature.terms.get(&source.term))
            else {
                return Some(None);
            };
            let SignatureTerm::Alias {
                source: target,
                scope: target_scope,
            } = term
            else {
                break term.clone();
            };
            if !aliases.insert(source) {
                return Some(None);
            }
            if source.binding != target.binding {
                arguments = None;
            }
            if self.published_signature(checker, *target_scope).is_some() {
                scope = *target_scope;
            }
            source = *target;
        };

        // A recursive type can reach its own projection through one or more definitions.
        // Its unresolved edge stays pending, so the library can report it at a fixed point.
        let mut child = |term| {
            let term = self.projection(Projection {
                source: DefinitionTerm {
                    binding: source.binding,
                    term,
                },
                scope,
                arguments,
            });
            (!self.contains(term, result)).then_some(term)
        };
        let shape = match &shape {
            SignatureTerm::Known(ty) => {
                let arguments = arguments.map(|id| self.projection_arguments[id].clone());
                return self.type_term(ty, arguments.as_deref()).map(Some);
            }
            SignatureTerm::Alias { .. } => unreachable!("aliases were resolved above"),
            SignatureTerm::Array(element) => child(*element).map(Term::Array),
            SignatureTerm::Function(parameters, returns) => {
                let parameters = parameters
                    .iter()
                    .copied()
                    .map(&mut child)
                    .collect::<Option<_>>();
                parameters
                    .zip(child(*returns))
                    .map(|(parameters, returns)| Term::Function(parameters, returns))
            }
            SignatureTerm::Named(TypeTarget::Parameter(parameter), _)
                if let Some(arguments) = arguments =>
            {
                let parameter = self.projection_arguments[arguments][*parameter];
                return Some((!self.contains(parameter, result)).then_some(parameter));
            }
            SignatureTerm::Named(target, arguments) => arguments
                .iter()
                .copied()
                .map(child)
                .collect::<Option<_>>()
                .map(|arguments| Term::Named(*target, arguments)),
            SignatureTerm::Union(arms) => arms
                .iter()
                .copied()
                .map(child)
                .collect::<Option<_>>()
                .map(Term::Union),
        };
        Some(shape.map(|term| self.term(term)))
    }

    fn defer(&mut self, dependencies: Vec<TermId>, operation: Operation<'expr>) -> TermId {
        let result = self.term(Term::Pending(dependencies));
        self.pending_operations
            .push(PendingOperation { result, operation });
        result
    }

    fn awaiting_type(&self, id: TermId) -> bool {
        matches!(
            self.terms[id],
            Term::Pending(_)
                | Term::Match {
                    arguments: Some(_),
                    ..
                }
        )
    }

    fn call(
        &mut self,
        checker: &mut Checker<'expr, '_>,
        callee: TermId,
        arguments: &'expr [Expr],
    ) -> Option<TermId> {
        let actual = arguments
            .iter()
            .map(|argument| self.expression(checker, argument, ExprUse::Expected))
            .collect::<Option<Vec<_>>>()?;
        let callee = self.representative(callee);
        if self.awaiting_type(callee) {
            let dependencies = std::iter::once(callee).chain(actual).collect();
            return Some(self.defer(dependencies, Operation::Call(arguments)));
        }
        self.apply_call(callee, &actual, arguments)
    }

    fn apply_call(
        &mut self,
        mut callee: TermId,
        actual: &[TermId],
        arguments: &[Expr],
    ) -> Option<TermId> {
        if let Term::Match {
            ty,
            arguments: None,
        } = &self.terms[callee]
        {
            let signature = upper_bound(ty.upper()).clone();
            if !matches!(signature, Type::Function { .. }) {
                return None;
            }
            callee = self.type_term(&signature, None)?;
        }
        if let Term::Function(parameters, result) = &self.terms[callee] {
            if parameters.len() != actual.len() {
                return None;
            }
            self.requirements
                .extend(arguments.iter().zip(actual).zip(parameters).map(
                    |((expr, &actual), &expected)| Requirement {
                        actual,
                        expected,
                        expression: Some(ptr::from_ref(expr)),
                    },
                ));
            return Some(*result);
        }
        let result = self.term(Term::Variable);
        let callable = self.term(Term::Function(actual.to_vec(), result));
        self.equalities.push((callee, callable));
        Some(result)
    }

    fn array(
        &mut self,
        checker: &mut Checker<'expr, '_>,
        items: &'expr [Expr],
        usage: ExprUse,
    ) -> Option<TermId> {
        let element = self.term(Term::Variable);
        let mut item_types = Vec::new();
        for item in items {
            let actual = self.expression(checker, item, usage)?;
            item_types.push(actual);
            self.requirements.push(Requirement {
                actual,
                expected: element,
                expression: Some(ptr::from_ref(item)),
            });
        }
        self.array_items.insert(element, item_types);
        Some(self.term(Term::Array(element)))
    }

    fn collect_local_definition(
        &mut self,
        checker: &mut Checker<'expr, '_>,
        definition: &'expr BindingDefinition,
    ) -> Option<()> {
        let id = checker.local_id(&definition.name);
        let parameters = definition.parameters.as_deref().unwrap_or_default();
        if parameters
            .iter()
            .any(|parameter| !parameter.bounds.is_empty())
        {
            return None;
        }
        let start = ScopeStart {
            terms: self.terms.len(),
            equalities: self.equalities.len(),
            requirements: self.requirements.len(),
            matches: self.pending_matches.len(),
            operations: self.pending_operations.len(),
        };
        let values = self.local_values.clone();
        let schemes = self.local_schemes.clone();
        let signatures = self.local_signatures.clone();
        let enclosing = checker.type_parameters.len();
        let type_parameters = checker
            .type_parameters
            .iter()
            .copied()
            .chain(parameters)
            .collect();
        let outer = std::mem::replace(&mut checker.type_parameters, type_parameters);
        let outer_references = std::mem::take(&mut self.local_references);
        let root = self.expression(checker, &definition.expr, ExprUse::Value);
        let type_parameters = std::mem::replace(&mut checker.type_parameters, outer);
        let references = std::mem::replace(&mut self.local_references, outer_references);
        let root = root?;

        let mut isolated = self.isolate_definition(start);
        isolated.local_references = references;
        self.local_values = values;
        self.local_schemes = schemes;
        isolated.local_signatures = std::mem::replace(&mut self.local_signatures, signatures);
        isolated
            .local_signatures
            .retain(|id, _| !self.local_signatures.contains_key(id));
        self.local_signatures
            .insert(id, Rc::new(isolated.signature(id, root)));
        let captures = isolated.unresolved_captures(root);
        let probe = (!captures.is_empty()).then(|| {
            let mut constraints = isolated.clone();
            constraints.frozen_terms = 0;
            constraints.scope_parameters.clone_from(&captures);
            let root = constraints.term(Term::Function(captures.clone(), root));
            Box::new(ConstraintWork { constraints, root })
        });
        self.defer(
            captures,
            Operation::Local {
                id,
                plan: Box::new(isolated),
                probe,
                capture_types: HashSet::new(),
                root,
                type_parameters,
                captures_bound: false,
                enclosing,
            },
        );
        Some(())
    }

    fn unresolved_captures(&self, root: TermId) -> Vec<TermId> {
        let mut captures = BTreeSet::new();
        let mut record = |id| {
            if id < self.frozen_terms && self.concrete_type(id).is_none() {
                captures.insert(id);
            }
        };
        record(root);
        for &(left, right) in &self.equalities {
            record(left);
            record(right);
        }
        for requirement in &self.requirements {
            record(requirement.actual);
            record(requirement.expected);
        }
        for term in &self.terms[self.frozen_terms..] {
            match term {
                Term::Link(id) | Term::Array(id) => record(*id),
                Term::Named(_, arguments) | Term::Union(arguments) | Term::Pending(arguments) => {
                    arguments.iter().copied().for_each(&mut record);
                }
                Term::Function(parameters, result) => {
                    parameters.iter().copied().for_each(&mut record);
                    record(*result);
                }
                Term::Match { arguments, .. } => {
                    arguments
                        .iter()
                        .flatten()
                        .flatten()
                        .copied()
                        .for_each(&mut record);
                }
                Term::Variable => {}
            }
        }
        captures.into_iter().collect()
    }

    fn isolate_definition(&mut self, start: ScopeStart) -> Self {
        let mut applications = HashMap::new();
        self.applications.retain(|&name, terms| {
            let outside = terms.iter().all(|&term| term < start.terms);
            if !outside {
                applications.insert(name, terms.clone());
            }
            outside
        });
        let mut lambda_parameters = HashMap::new();
        self.lambda_parameters.retain(|&lambda, terms| {
            let outside = terms.iter().all(|&term| term < start.terms);
            if !outside {
                lambda_parameters.insert(lambda, terms.clone());
            }
            outside
        });
        let isolated = Self {
            terms: self.terms.clone(),
            defer_definitions: self.defer_definitions,
            projections: self.projections.clone(),
            projection_sources: self.projection_sources.clone(),
            projection_arguments: self.projection_arguments.clone(),
            frozen_terms: start.terms,
            equalities: self.equalities.split_off(start.equalities),
            requirements: self.requirements.split_off(start.requirements),
            local_values: self.local_values.clone(),
            local_schemes: self.local_schemes.clone(),
            lambda_parameters,
            applications,
            array_items: self.array_items.split_off(&start.terms),
            pending_matches: self.pending_matches.split_off(start.matches),
            pending_operations: self.pending_operations.split_off(start.operations),
            ..Self::default()
        };
        self.projections.retain(|_, term| *term < start.terms);
        self.projection_sources
            .retain(|&term, _| term < start.terms);
        isolated
    }

    fn reference(
        &mut self,
        checker: &mut Checker<'expr, '_>,
        reference: &'expr NameReference,
        called: bool,
    ) -> Option<TermId> {
        let key = ptr::from_ref(&reference.name);
        let id = match checker.value_targets[&key] {
            ValueTarget::Binding(id) => id,
            ValueTarget::Constructor(owner, parameters) => {
                if self.constructor_ready(checker, owner) {
                    return self.constructor(checker, owner, parameters, reference, called);
                }
                return Some(self.defer(
                    vec![],
                    Operation::Constructor(owner, parameters, reference, called),
                ));
            }
        };
        if let Some(scheme) = self.local_schemes.get(&id).cloned() {
            self.reference_arguments(checker, reference, scheme.parameters, called)?;
            if !self
                .local_references
                .iter()
                .any(|&(target, _)| target == id)
            {
                self.local_references.push((id, &reference.name));
            }
            return Some(self.defer(
                vec![],
                Operation::Definition {
                    id,
                    reference,
                    called,
                },
            ));
        }
        if reference.type_arguments.is_none() {
            if let Some(&ty) = self.local_values.get(&id) {
                return Some(ty);
            }
            if let Some(ty) = checker.local_types.get(&id) {
                return self.type_term(ty, None);
            }
        }
        let binding = checker.binding(id)?;
        if binding
            .parameters
            .iter()
            .any(|parameter| !parameter.bounds.is_empty())
        {
            return None;
        }
        if let State::Failed(failure) = binding.state {
            self.dependency_error = Some(checker.propagate_failure(failure));
            return None;
        }
        if self.defer_definitions
            && id.0 < checker.bindings.len()
            && matches!(binding.state, State::Pending(_) | State::Inferring)
        {
            checker.record_incomplete_dependency(id, reference.name.cursor);
            return Some(self.defer(
                vec![],
                Operation::Definition {
                    id,
                    reference,
                    called,
                },
            ));
        }
        if matches!(binding.state, State::Pending(_) | State::Inferring)
            && let Some(signature) = checker.inferred_binding_type(id).or_else(|| {
                checker
                    .local_solutions
                    .get(&id)
                    .map(|solution| &solution.ty)
            })
        {
            return self.reference_type(
                checker,
                reference,
                signature,
                vec![],
                binding.parameters.len(),
                called,
            );
        }
        if matches!(binding.state, State::Pending(_))
            && let Err(error) = checker.infer_binding(id, reference.name.cursor)
        {
            self.dependency_error = Some(error);
            return None;
        }
        let binding = checker.binding(id)?;
        let signature = match &binding.state {
            State::Declared(ty) => ty,
            State::Checked(expr) => &expr.ty,
            _ => return None,
        };
        let count = binding.parameters.len();
        if count == 0 {
            return if reference.type_arguments.is_none() {
                self.type_term(signature, None)
            } else {
                None
            };
        }
        let fixed = (0..binding.enclosing_type_parameters.len())
            .map(|index| self.term(Term::Named(TypeTarget::Parameter(index), vec![])))
            .collect();
        self.reference_type(checker, reference, signature, fixed, count, called)
    }

    fn member_owner(&self, receiver: TermId) -> Option<(TypeId, &[TermId])> {
        let Term::Named(TypeTarget::Declaration(owner), arguments) =
            &self.terms[self.representative(receiver)]
        else {
            return None;
        };
        Some((*owner, arguments))
    }

    fn constructor_ready(&self, checker: &Checker<'expr, '_>, owner: TypeId) -> bool {
        !self.defer_definitions
            || self.published_constructor(checker, owner).is_some()
            || checker.type_candidates[owner.0].constructor.is_some()
            || match checker.members[owner.0] {
                Some(MemberState::Pending(body) | MemberState::Inferring(body)) => body
                    .constructor
                    .iter()
                    .all(|parameter| parameter.item.ty.is_some()),
                _ => true,
            }
    }

    fn constructor(
        &mut self,
        checker: &mut Checker<'expr, '_>,
        owner: TypeId,
        parameters: &[crate::syntax::TypeParameter],
        reference: &NameReference,
        called: bool,
    ) -> Option<TermId> {
        if let Some(source) = self.published_constructor(checker, owner) {
            if parameters
                .iter()
                .any(|parameter| !parameter.bounds.is_empty())
            {
                return None;
            }
            checker.record_checked_dependency(super::Definition::Type(owner));
            let explicit =
                self.reference_arguments(checker, reference, parameters.len(), called)?;
            return self.project_reference(reference, source, vec![], &explicit);
        }
        let signature = checker
            .constructor_type(owner, parameters, reference.name.cursor)
            .ok()?;
        self.reference_type(
            checker,
            reference,
            &signature,
            vec![],
            parameters.len(),
            called,
        )
    }

    fn published_constructor(
        &self,
        checker: &Checker<'expr, '_>,
        owner: TypeId,
    ) -> Option<DefinitionTerm> {
        if !matches!(
            checker.members[owner.0],
            Some(MemberState::Pending(_) | MemberState::Inferring(_))
        ) {
            return None;
        }
        let binding = checker.constructor_id(owner);
        let (_, signature) = checker.type_signatures.get(&binding)?;
        Some(DefinitionTerm {
            binding,
            term: signature.root,
        })
    }

    fn member_ready(
        &self,
        checker: &Checker<'expr, '_>,
        receiver: TermId,
        name: &NameReference,
    ) -> bool {
        self.member_owner(receiver).is_some_and(|(owner, _)| {
            !self.defer_definitions
                || Self::published_member(checker, owner, name).is_some()
                || !matches!(
                    checker.members[owner.0],
                    Some(MemberState::Pending(_) | MemberState::Inferring(_))
                )
        })
    }

    fn published_member<'s>(
        checker: &'s Checker<'expr, '_>,
        owner: TypeId,
        name: &NameReference,
    ) -> Option<(DefinitionTerm, &'expr [crate::syntax::TypeParameter])> {
        let Some(MemberState::Pending(body) | MemberState::Inferring(body)) =
            &checker.members[owner.0]
        else {
            return None;
        };
        let definition = &body
            .bindings
            .iter()
            .find(|binding| binding.item.name.as_str() == name.name.as_str())?
            .item;
        let binding = checker.local_id(&definition.name);
        let (_, signature) = checker.type_signatures.get(&binding)?;
        Some((
            DefinitionTerm {
                binding,
                term: signature.root,
            },
            definition.parameters.as_deref().unwrap_or_default(),
        ))
    }

    fn member(
        &mut self,
        checker: &mut Checker<'expr, '_>,
        receiver: TermId,
        name: &NameReference,
        called: bool,
    ) -> Option<TermId> {
        let (owner, fixed) = self.member_owner(receiver)?;
        let fixed = fixed.to_vec();
        if let Some((source, parameters)) = Self::published_member(checker, owner, name) {
            if parameters
                .iter()
                .any(|parameter| !parameter.bounds.is_empty())
            {
                return None;
            }
            checker.record_checked_dependency(super::Definition::Type(owner));
            let explicit = self.reference_arguments(checker, name, parameters.len(), called)?;
            return self.project_reference(name, source, fixed, &explicit);
        }
        let (_, declaration) = checker
            .member_declaration_for(owner, name, name.name.cursor)
            .ok()??;
        let count = declaration.type_parameters.len();
        let ty = declaration.ty.clone();
        self.reference_type(checker, name, &ty, fixed, count, called)
    }

    fn reference_type(
        &mut self,
        checker: &Checker<'expr, '_>,
        reference: &NameReference,
        signature: &Type,
        fixed: Vec<TermId>,
        count: usize,
        called: bool,
    ) -> Option<TermId> {
        let explicit = self.reference_arguments(checker, reference, count, called)?;
        self.instantiate(ptr::from_ref(&reference.name), signature, fixed, &explicit)
    }

    fn reference_arguments(
        &self,
        checker: &Checker<'expr, '_>,
        reference: &NameReference,
        count: usize,
        called: bool,
    ) -> Option<Vec<Option<Type>>> {
        if count > 0 && reference.type_arguments.is_none() && !called {
            return None;
        }
        Some(
            checker
                .explicit_type_arguments(reference, count, reference.name.cursor)
                .ok()?
                .unwrap_or_else(|| vec![None; count]),
        )
    }

    fn application(
        &mut self,
        key: *const Identifier,
        signature: &Type,
        fixed: &[Type],
        explicit: &[Option<Type>],
    ) -> Option<TermId> {
        let substitutions = fixed
            .iter()
            .map(|ty| self.type_term(ty, None))
            .collect::<Option<Vec<_>>>()?;
        self.instantiate(key, signature, substitutions, explicit)
    }

    fn instantiate(
        &mut self,
        key: *const Identifier,
        signature: &Type,
        mut substitutions: Vec<TermId>,
        explicit: &[Option<Type>],
    ) -> Option<TermId> {
        let fixed = substitutions.len();
        substitutions.extend(self.type_argument_terms(explicit)?);
        let arguments = substitutions[fixed..].to_vec();
        let ty = self.type_term(signature, Some(&substitutions))?;
        if !arguments.is_empty() {
            self.applications.insert(key, arguments);
        }
        Some(ty)
    }

    fn type_argument_terms(&mut self, arguments: &[Option<Type>]) -> Option<Vec<TermId>> {
        arguments
            .iter()
            .map(|argument| match argument {
                Some(ty) => self.type_term(ty, None),
                None => Some(self.term(Term::Variable)),
            })
            .collect()
    }

    fn type_term(&mut self, ty: &Type, arguments: Option<&[TermId]>) -> Option<TermId> {
        let term = match ty {
            Type::Named {
                target: TypeTarget::Parameter(index),
                ..
            } if let Some(arguments) = arguments => {
                return arguments.get(*index).copied();
            }
            Type::Named {
                target,
                arguments: parts,
            } => Term::Named(
                *target,
                parts
                    .iter()
                    .map(|ty| self.type_term(ty, arguments))
                    .collect::<Option<_>>()?,
            ),
            Type::Array(element) => Term::Array(self.type_term(element, arguments)?),
            Type::Function { parameters, result } => Term::Function(
                parameters
                    .iter()
                    .map(|ty| self.type_term(ty, arguments))
                    .collect::<Option<_>>()?,
                self.type_term(result, arguments)?,
            ),
            Type::Union(items) => {
                let mut alternatives = Vec::new();
                for item in items {
                    collect_alternatives(&mut alternatives, item.clone());
                }
                Term::Union(
                    alternatives
                        .iter()
                        .map(|ty| self.type_term(ty, arguments))
                        .collect::<Option<_>>()?,
                )
            }
            Type::Match(ty) => {
                let arguments = arguments.map(|arguments| {
                    arguments
                        .iter()
                        .enumerate()
                        .map(|(index, &argument)| {
                            ty.references_parameter(&|parameter| parameter == index)
                                .then_some(argument)
                        })
                        .collect()
                });
                if arguments.is_some() {
                    self.pending_matches.push(self.terms.len());
                }
                Term::Match {
                    ty: ty.clone(),
                    arguments,
                }
            }
        };
        Some(self.term(term))
    }

    fn term(&mut self, term: Term) -> TermId {
        let id = self.terms.len();
        self.terms.push(term);
        id
    }

    fn representative(&self, mut id: TermId) -> TermId {
        while let Term::Link(next) = self.terms[id] {
            id = next;
        }
        id
    }

    fn contains(&self, id: TermId, variable: TermId) -> bool {
        let id = self.representative(id);
        if id == variable {
            return true;
        }
        match &self.terms[id] {
            Term::Named(_, arguments) | Term::Union(arguments) | Term::Pending(arguments) => {
                arguments.iter().any(|&id| self.contains(id, variable))
            }
            Term::Array(element) => self.contains(*element, variable),
            Term::Function(parameters, result) => parameters
                .iter()
                .chain([result])
                .any(|&id| self.contains(id, variable)),
            Term::Match { arguments, .. } => arguments
                .iter()
                .flatten()
                .flatten()
                .any(|&id| self.contains(id, variable)),
            Term::Variable => false,
            Term::Link(_) => unreachable!("a representative has no link"),
        }
    }

    fn solve_equalities(
        &mut self,
        mut equalities: Vec<(TermId, TermId)>,
        mut on_link: impl FnMut(TermId),
    ) -> Option<Vec<(TermId, TermId)>> {
        let mut unresolved = Vec::new();
        while let Some((left, right)) = equalities.pop() {
            let left = self.representative(left);
            let right = self.representative(right);
            if left == right {
                continue;
            }
            match (&self.terms[left], &self.terms[right]) {
                (Term::Pending(_), _) | (_, Term::Pending(_)) => {
                    unresolved.push((left, right));
                }
                (Term::Variable, _) if left >= self.frozen_terms && !self.contains(right, left) => {
                    self.terms[left] = Term::Link(right);
                    on_link(left);
                }
                (_, Term::Variable)
                    if right >= self.frozen_terms && !self.contains(left, right) =>
                {
                    self.terms[right] = Term::Link(left);
                    on_link(right);
                }
                (Term::Array(left), Term::Array(right)) => equalities.push((*left, *right)),
                (Term::Named(a, left), Term::Named(b, right))
                    if a == b && left.len() == right.len() =>
                {
                    equalities.extend(left.iter().copied().zip(right.iter().copied()));
                }
                (Term::Function(left, a), Term::Function(right, b))
                    if left.len() == right.len() =>
                {
                    equalities.extend(left.iter().copied().zip(right.iter().copied()));
                    equalities.push((*a, *b));
                }
                (Term::Union(_) | Term::Match { .. }, _)
                | (_, Term::Union(_) | Term::Match { .. }) => {
                    match (self.concrete_type(left), self.concrete_type(right)) {
                        (Some(left), Some(right)) if same_type(&left, &right) => {}
                        (Some(_), Some(_)) => return None,
                        _ => unresolved.push((left, right)),
                    }
                }
                _ => return None,
            }
        }
        Some(unresolved)
    }

    fn step(
        &mut self,
        checker: &mut Checker<'expr, '_>,
        root: TermId,
    ) -> Result<SolveStep, CheckError> {
        let branches = self.resolve_operations(checker);
        if let Some(error) = self.dependency_error.take() {
            return Err(error);
        }
        let Some(branches) = branches else {
            return Ok(SolveStep::Unsupported);
        };
        Ok(match self.solve_pending(root) {
            SolveStep::Pending { changed } => SolveStep::Pending {
                changed: changed || branches,
            },
            result => result,
        })
    }

    fn finish(
        &mut self,
        checker: &mut Checker<'expr, '_>,
        root: TermId,
    ) -> Result<SolveStep, CheckError> {
        loop {
            match self.step(checker, root)? {
                SolveStep::Pending { changed: true } => {}
                step => return Ok(step),
            }
        }
    }

    fn solve_pending(&mut self, root: TermId) -> SolveStep {
        let resolved_match = self.resolve_matches();
        let equalities = std::mem::take(&mut self.equalities);
        let mut linked = false;
        let Some(unresolved) = self.solve_equalities(equalities, |_| linked = true) else {
            return SolveStep::Conflict;
        };
        if self.requirements.is_empty()
            && unresolved.is_empty()
            && self.pending_operations.is_empty()
        {
            return match self.solution(root) {
                Some(solution) => SolveStep::Solved(solution),
                None => SolveStep::Pending {
                    changed: linked || resolved_match,
                },
            };
        }

        let mut pending = std::mem::take(&mut self.requirements);
        let count = pending.len();
        let mut conflict = false;
        pending.retain(|requirement| match self.satisfy(requirement) {
            RequirementState::Satisfied => false,
            RequirementState::Pending => true,
            RequirementState::Conflict => {
                conflict = true;
                false
            }
        });
        if conflict {
            return SolveStep::Conflict;
        }

        let changed = resolved_match
            || linked
            || pending.len() != count
            || self.add_bound_equalities(&pending)
            || self.add_residual_equalities(&pending, &unresolved);
        self.requirements.extend(pending);
        self.equalities.extend(unresolved);
        SolveStep::Pending { changed }
    }

    fn resolve_matches(&mut self) -> bool {
        let mut pending = std::mem::take(&mut self.pending_matches);
        let count = pending.len();
        pending.retain(|&id| {
            let Term::Match {
                ty,
                arguments: Some(arguments),
            } = &self.terms[id]
            else {
                unreachable!("only matches awaiting type arguments are pending");
            };
            let substitutions = arguments
                .iter()
                .enumerate()
                .map(|(index, argument)| match argument {
                    Some(id) => self.concrete_type(*id),
                    None => Some(Type::Named {
                        target: TypeTarget::Parameter(index),
                        arguments: vec![],
                    }),
                })
                .collect::<Option<Vec<_>>>();
            let Some(substitutions) = substitutions else {
                return true;
            };
            let ty = ty.substitute(&substitutions);
            let resolved = self
                .type_term(&ty, None)
                .expect("a resolved match type is representable");
            self.terms[id] = Term::Link(resolved);
            false
        });
        self.pending_matches = pending;
        self.pending_matches.len() != count
    }

    fn satisfy(&mut self, requirement: &Requirement) -> RequirementState {
        let actual = self.representative(requirement.actual);
        let required = self.representative(requirement.expected);
        if actual == required {
            return RequirementState::Satisfied;
        }
        if let (Some(actual_type), Some(required_type)) =
            (self.concrete_type(actual), self.concrete_type(required))
        {
            if !is_assignable(&actual_type, &required_type) {
                return RequirementState::Conflict;
            }
            if matches!(required_type, Type::Union(_))
                && !matches!(actual_type, Type::Union(_))
                && !contains_match_type(&actual_type)
                && let Some(expression) = requirement.expression
            {
                self.expected.insert(expression, actual_type);
            }
            return RequirementState::Satisfied;
        }
        if let Term::Union(arms) = &self.terms[actual]
            && !matches!(self.terms[required], Term::Variable)
            && !self.awaiting_type(required)
        {
            self.requirements
                .extend(arms.iter().map(|&actual| Requirement {
                    actual,
                    expected: required,
                    expression: None,
                }));
            return RequirementState::Satisfied;
        }
        if let Term::Union(alternatives) = &self.terms[required] {
            if self.concrete_type(required).is_none()
                || matches!(self.terms[actual], Term::Match { .. } | Term::Pending(_))
            {
                return RequirementState::Pending;
            }
            let mut matching = alternatives
                .clone()
                .into_iter()
                .filter(|&alternative| self.compatible(actual, alternative));
            if let Some(alternative) = matching.next()
                && matching.next().is_none()
                && let Some(ty) = self.concrete_type(alternative)
            {
                if let Some(expression) = requirement.expression {
                    self.expected.insert(expression, ty);
                }
                self.equalities.push((actual, alternative));
                return RequirementState::Satisfied;
            }
            return RequirementState::Pending;
        }
        if matches!(
            self.terms[actual],
            Term::Variable | Term::Match { .. } | Term::Pending(_)
        ) || matches!(
            self.terms[required],
            Term::Variable | Term::Match { .. } | Term::Pending(_)
        ) {
            return RequirementState::Pending;
        }
        self.equalities.push((actual, required));
        RequirementState::Satisfied
    }

    fn solution(&mut self, root: TermId) -> Option<BindingSolution> {
        let ty = self.concrete_type(root)?;
        let applications = self
            .applications
            .iter()
            .map(|(&name, arguments)| {
                let arguments = arguments
                    .iter()
                    .map(|&id| self.concrete_type(id))
                    .collect::<Option<_>>()?;
                Some((name, arguments))
            })
            .collect::<Option<_>>()?;
        let lambda_parameters = self
            .lambda_parameters
            .iter()
            .map(|(&lambda, parameters)| {
                Some((
                    lambda,
                    parameters
                        .iter()
                        .map(|&id| self.concrete_type(id))
                        .collect::<Option<_>>()?,
                ))
            })
            .collect::<Option<_>>()?;
        Some(BindingSolution {
            ty,
            applications,
            expected: std::mem::take(&mut self.expected),
            lambda_parameters,
            locals: (!self.local_solutions.is_empty())
                .then(|| Rc::new(std::mem::take(&mut self.local_solutions))),
        })
    }

    fn add_bound_equalities(&mut self, requirements: &[Requirement]) -> bool {
        let mut bounds = BTreeMap::<TermId, Bounds>::new();
        let mut links = Vec::new();
        for requirement in requirements {
            let actual = self.representative(requirement.actual);
            let expected = self.representative(requirement.expected);
            match (&self.terms[actual], &self.terms[expected]) {
                (Term::Variable, Term::Variable) if actual != expected => {
                    links.push((actual, expected))
                }
                (Term::Variable, _) => {
                    if let Some(ty) = self.concrete_type(expected) {
                        bounds.entry(actual).or_default().upper.push(ty);
                    }
                }
                (_, Term::Variable) => {
                    if let Some(ty) = self.concrete_type(actual) {
                        bounds.entry(expected).or_default().lower.push(ty);
                    }
                }
                _ => {}
            }
        }
        loop {
            let mut changed = false;
            for &(source, target) in &links {
                let lower = bounds.get(&source).map(|bounds| bounds.lower.clone());
                let upper = bounds.get(&target).map(|bounds| bounds.upper.clone());
                if let Some(lower) = lower {
                    changed |= add_bounds(&mut bounds.entry(target).or_default().lower, lower);
                }
                if let Some(upper) = upper {
                    changed |= add_bounds(&mut bounds.entry(source).or_default().upper, upper);
                }
            }
            if !changed {
                break;
            }
        }
        let mut provisional = BTreeMap::<TermId, Vec<Type>>::new();
        for (source, target) in &links {
            let generic = self
                .applications
                .values()
                .flatten()
                .any(|&argument| self.representative(argument) == *target);
            if generic
                && bounds
                    .get(target)
                    .is_none_or(|bounds| bounds.lower.is_empty())
                && let Some(source) = bounds.get(source)
            {
                add_bounds(
                    provisional.entry(*target).or_default(),
                    source.upper.clone(),
                );
            }
        }
        for (&target, types) in &provisional {
            let mut allowed = types.clone();
            if let Some(target) = bounds.get(&target) {
                add_bounds(&mut allowed, target.upper.clone());
            }
            if let Some(candidate) = intersect(&allowed) {
                add_bounds(
                    &mut bounds.entry(target).or_default().upper,
                    vec![candidate.clone()],
                );
                for &(source, destination) in &links {
                    if destination == target {
                        add_bounds(
                            &mut bounds.entry(source).or_default().upper,
                            vec![candidate.clone()],
                        );
                    }
                }
            }
        }
        let mut from_inputs = Vec::new();
        let mut from_expectations = Vec::new();
        for (variable, bounds) in bounds {
            let array_items = self
                .array_items
                .iter()
                .filter(|&(&id, _)| self.representative(id) == variable)
                .flat_map(|(_, items)| items.iter().copied())
                .collect::<Vec<_>>();
            let parameter = self
                .lambda_parameters
                .values()
                .flatten()
                .chain(&self.scope_parameters)
                .any(|&id| self.representative(id) == variable);
            let fits = |ty: &Type| {
                bounds.lower.iter().all(|lower| is_assignable(lower, ty))
                    && bounds.upper.iter().all(|upper| is_assignable(ty, upper))
            };
            let from_lower = if !array_items.is_empty() {
                let mut alternatives = Vec::new();
                if let Some(items) = self.branch_inputs(&array_items) {
                    for ty in items {
                        collect_alternatives(&mut alternatives, ty);
                    }
                    Some(union_type(alternatives))
                } else {
                    None
                }
            } else {
                bounds.lower.iter().find(|ty| fits(ty)).cloned()
            };
            if let Some(candidate) = from_lower.filter(|ty| fits(ty)) {
                from_inputs.push((variable, candidate));
            } else if let Some(candidate) = intersect(&bounds.upper).filter(|ty| {
                (parameter || !matches!(ty, Type::Union(_)) || !bounds.lower.is_empty()) && fits(ty)
            }) {
                from_expectations.push((variable, candidate));
            }
        }
        let candidates = if from_inputs.is_empty() {
            from_expectations
        } else {
            from_inputs
        };
        let mut changed = false;
        for (variable, candidate) in candidates {
            if let Some(term) = self.type_term(&candidate, None) {
                self.equalities.push((variable, term));
                changed = true;
            }
        }
        changed
    }

    fn add_residual_equalities(
        &mut self,
        requirements: &[Requirement],
        equalities: &[(TermId, TermId)],
    ) -> bool {
        let mut residuals = BTreeMap::<TermId, Vec<Type>>::new();
        let coverage = requirements.iter().map(|r| (r.expected, r.actual));
        let equivalence = equalities.iter().flat_map(|&(a, b)| [(a, b), (b, a)]);
        for (pattern, input) in coverage.chain(equivalence) {
            let pattern = self.representative(pattern);
            if !matches!(self.terms[pattern], Term::Union(_)) {
                continue;
            }
            let Some(input) = self.concrete_type(input) else {
                continue;
            };
            let mut fixed = Vec::new();
            let mut open = Vec::new();
            if !self.union_arms(pattern, &mut fixed, &mut open) || open.is_empty() {
                continue;
            }
            let Some(remainder) = union_remainder(&input, fixed) else {
                continue;
            };
            for variable in open {
                let alternatives = residuals.entry(variable).or_default();
                for ty in &remainder {
                    collect_alternatives(alternatives, ty.clone());
                }
            }
        }
        let changed = !residuals.is_empty();
        for (variable, remainder) in residuals {
            let ty = self
                .type_term(&union_type(remainder), None)
                .expect("a residual of representable types is representable");
            self.equalities.push((variable, ty));
        }
        changed
    }

    fn union_arms(&self, id: TermId, fixed: &mut Vec<Type>, open: &mut Vec<TermId>) -> bool {
        let id = self.representative(id);
        match &self.terms[id] {
            Term::Union(arms) => arms.iter().all(|&arm| self.union_arms(arm, fixed, open)),
            Term::Variable => {
                open.push(id);
                true
            }
            _ => {
                if let Some(ty) = self.concrete_type(id) {
                    fixed.push(ty);
                    true
                } else {
                    false
                }
            }
        }
    }

    fn compatible(&mut self, left: TermId, right: TermId) -> bool {
        let mut linked = Vec::new();
        let compatible = self
            .solve_equalities(vec![(left, right)], |id| linked.push(id))
            .is_some_and(|unresolved| {
                unresolved.into_iter().all(|(left, right)| {
                    self.fixed_union_arms_fit(left, right) && self.fixed_union_arms_fit(right, left)
                }) && self.array_items.iter().all(|(&element, items)| {
                    self.concrete_type(element).is_none_or(|expected| {
                        items.iter().all(|&item| {
                            self.concrete_type(item)
                                .is_none_or(|actual| is_assignable(&actual, &expected))
                        })
                    })
                })
            });
        for id in linked {
            self.terms[id] = Term::Variable;
        }
        compatible
    }

    fn fixed_union_arms_fit(&self, pattern: TermId, known: TermId) -> bool {
        let pattern = self.representative(pattern);
        let Term::Union(arms) = &self.terms[pattern] else {
            return true;
        };
        let Some(known) = self.concrete_type(known) else {
            return true;
        };
        arms.iter().all(|&arm| {
            self.concrete_type(arm)
                .is_none_or(|fixed| is_assignable(&fixed, &known))
        })
    }

    fn concrete_type(&self, id: TermId) -> Option<Type> {
        Some(match &self.terms[self.representative(id)] {
            Term::Named(target, arguments) => Type::Named {
                target: *target,
                arguments: arguments
                    .iter()
                    .map(|&id| self.concrete_type(id))
                    .collect::<Option<_>>()?,
            },
            Term::Array(element) => Type::Array(Box::new(self.concrete_type(*element)?)),
            Term::Function(parameters, result) => Type::Function {
                parameters: parameters
                    .iter()
                    .map(|&id| self.concrete_type(id))
                    .collect::<Option<_>>()?,
                result: Box::new(self.concrete_type(*result)?),
            },
            Term::Union(alternatives) => Type::Union(
                alternatives
                    .iter()
                    .map(|&id| self.concrete_type(id))
                    .collect::<Option<_>>()?,
            ),
            Term::Match {
                ty,
                arguments: None,
            } => Type::Match(ty.clone()),
            Term::Match {
                arguments: Some(_), ..
            } => return None,
            Term::Variable | Term::Pending(_) => return None,
            Term::Link(_) => unreachable!("a representative has no link"),
        })
    }
}

fn add_bounds(existing: &mut Vec<Type>, new: Vec<Type>) -> bool {
    let mut changed = false;
    for ty in new {
        if !existing.iter().any(|old| same_type(old, &ty)) {
            existing.push(ty);
            changed = true;
        }
    }
    changed
}

pub(super) fn union_remainder(input: &Type, fixed: Vec<Type>) -> Option<Vec<Type>> {
    let mut covered = Vec::new();
    for ty in fixed {
        collect_alternatives(&mut covered, ty);
    }
    let mut alternatives = Vec::new();
    collect_alternatives(&mut alternatives, input.clone());
    let has_coverage = !covered.is_empty();
    let covered = Type::Union(covered);
    alternatives.retain(|ty| !is_assignable(ty, &covered));
    if has_coverage
        && !alternatives.is_empty()
        && (has_parameter(&covered, 0) || alternatives.iter().any(|ty| has_parameter(ty, 0)))
    {
        // Types from an enclosing definition can overlap after specialization.
        return None;
    }
    Some(alternatives)
}

pub(super) fn union_type(mut alternatives: Vec<Type>) -> Type {
    if alternatives.len() == 1 {
        alternatives.pop().unwrap()
    } else {
        Type::Union(alternatives)
    }
}

#[cfg(test)]
mod tests {
    use super::{Constraints, Requirement, SolveStep, Term};
    use crate::{
        parse_from_str,
        semantics::{CheckError, Type, TypeId, TypeTarget, check_bindings},
    };

    #[test]
    fn one_pass_can_make_progress_before_the_requested_type_is_ready() {
        let mut constraints = Constraints::default();
        let root = constraints.term(Term::Variable);
        let known = constraints.term(Term::Named(TypeTarget::Declaration(TypeId(0)), vec![]));
        constraints.requirements.push(Requirement {
            actual: root,
            expected: known,
            expression: None,
        });
        assert!(matches!(
            constraints.solve_pending(root),
            SolveStep::Pending { changed: true }
        ));
        assert!(matches!(
            constraints.solve_pending(root),
            SolveStep::Pending { changed: true }
        ));
        assert!(matches!(
            constraints.solve_pending(root),
            SolveStep::Solved(solution) if solution.ty == Type::Named {
                target: TypeTarget::Declaration(TypeId(0)),
                arguments: vec![],
            }
        ));
    }

    #[test]
    fn a_union_stays_whole_while_the_expected_type_is_a_pending_projection() {
        let mut constraints = Constraints::default();
        let first = constraints.term(Term::Named(TypeTarget::Declaration(TypeId(0)), vec![]));
        let second = constraints.term(Term::Named(TypeTarget::Declaration(TypeId(1)), vec![]));
        let union = constraints.term(Term::Union(vec![first, second]));
        let expected = constraints.term(Term::Pending(vec![]));
        constraints.requirements.push(Requirement {
            actual: union,
            expected,
            expression: None,
        });
        assert!(matches!(
            constraints.solve_pending(expected),
            SolveStep::Pending { changed: false }
        ));

        let parameter = constraints.term(Term::Variable);
        constraints.terms[expected] = Term::Link(parameter);
        assert!(matches!(
            constraints.solve_pending(expected),
            SolveStep::Pending { changed: true }
        ));
        assert!(matches!(
            constraints.solve_pending(expected),
            SolveStep::Pending { changed: true }
        ));
        assert!(matches!(
            constraints.solve_pending(expected),
            SolveStep::Solved(solution) if Some(&solution.ty) == constraints.concrete_type(union).as_ref()
        ));
    }

    #[test]
    fn a_stalled_cycle_is_distinct_from_a_type_conflict() {
        let mut constraints = Constraints::default();
        let left = constraints.term(Term::Variable);
        let right = constraints.term(Term::Variable);
        for (actual, expected) in [(left, right), (right, left)] {
            constraints.requirements.push(Requirement {
                actual,
                expected,
                expression: None,
            });
        }
        assert!(matches!(
            constraints.solve_pending(left),
            SolveStep::Pending { changed: false }
        ));

        let a = constraints.term(Term::Named(TypeTarget::Declaration(TypeId(0)), vec![]));
        let b = constraints.term(Term::Named(TypeTarget::Declaration(TypeId(1)), vec![]));
        constraints.equalities.extend([(left, a), (right, b)]);
        assert!(matches!(
            constraints.solve_pending(left),
            SolveStep::Conflict
        ));
    }

    #[test]
    fn nested_calls_share_constraints_from_the_enclosing_definition() {
        let module = parse_from_str(
            "type A: {}
             a: A
             id<T>: [T] T
             make<T>: [] T
             apply<I, O>: [[I] O, I] O
             consume: [A] A
             value = consume(apply(id<_>, make()))",
        )
        .unwrap();
        let checked = check_bindings(&module).unwrap();
        assert_eq!(checked.bindings[5].ty(), checked.bindings[0].ty());
    }

    #[test]
    fn a_specialized_match_result_can_resolve_another_generic_call() {
        let module = parse_from_str(
            "type A: {} type B: {} type Z: {}
             ab: A | B
             expected: Z | B
             toZ: [A] Z
             id<T>: [T] T
             apply<I, O>: [[I] O, I] O
             mapA<T> = [value: T] ?(value)[[hit: A] toZ(hit), [rest] rest]
             value = apply(id<_>, mapA(ab))",
        )
        .unwrap();
        let checked = check_bindings(&module).unwrap();
        assert_eq!(checked.bindings[6].ty(), checked.bindings[1].ty());
    }

    #[test]
    fn an_inferred_parameter_does_not_erase_a_symbolic_branch_result() {
        let module = parse_from_str(
            "type A: {} type B: {} type Z: {}
             a: A
             b: B
             expected: Z
             toZ: [A] Z
             use: [A] A
             mapA<T> = [value: T, y] ?(value)[[hit: A] toZ(y), [rest] (rest) { needed = use(y) }]
             mapped = mapA(a, a)
             untouched = mapA(b, a)",
        )
        .unwrap();
        let checked = check_bindings(&module).unwrap();
        assert_eq!(checked.bindings[6].ty(), checked.bindings[2].ty());
        assert_eq!(checked.bindings[7].ty(), checked.bindings[1].ty());
    }

    #[test]
    fn a_concrete_match_expression_can_resolve_a_callback_in_the_same_call() {
        let module = parse_from_str(
            "type A: {}
             a: A
             id<T>: [T] T
             apply<I, O>: [[I] O, I] O
             value = apply(id<_>, ?(a)[[hit: A] hit, [rest] a(a)])",
        )
        .unwrap();
        let checked = check_bindings(&module).unwrap();
        assert_eq!(checked.bindings[3].ty(), checked.bindings[0].ty());
        assert_eq!(checked.warnings.len(), 1);
    }

    #[test]
    fn a_match_waits_for_its_input_before_resolving_the_enclosing_call() {
        let module = parse_from_str(
            "type A: {}
             a: A
             identity<T>: [T] T
             apply<I, O>: [[I] O, I] O
             value = apply(identity<_>, ?(identity(a))[[hit: A] hit])",
        )
        .unwrap();
        let checked = check_bindings(&module).unwrap();
        assert_eq!(checked.bindings[3].ty(), checked.bindings[0].ty());
    }

    #[test]
    fn a_constructor_and_a_member_of_an_inferred_receiver_supply_type_constraints() {
        let module = parse_from_str(
            "type A: {}
             type Box<T>: [T] { project<U>: [U] T }
             a: A
             box: Box<A>
             identity<T>: [T] T
             apply<I, O>: [[I] O, I] O
             constructed = apply(identity<_>, Box(a))
             projected = apply(identity<_>, identity(box).project(a))",
        )
        .unwrap();
        let checked = check_bindings(&module).unwrap();
        assert_eq!(checked.bindings[4].ty(), checked.bindings[1].ty());
        assert_eq!(checked.bindings[5].ty(), checked.bindings[0].ty());
    }

    #[test]
    fn an_empty_array_can_wait_for_another_argument_in_the_same_definition() {
        let module = parse_from_str(
            "type A: {}
             a: A
             expected: *A
             identity<T>: [T] T
             choose<T>: [*T, T] *T
             apply<I, O>: [[I] O, I] O
             value = apply(identity<_>, choose(*(), a))",
        )
        .unwrap();
        let checked = check_bindings(&module).unwrap();
        assert_eq!(checked.bindings[5].ty(), checked.bindings[1].ty());
    }

    #[test]
    fn a_sibling_alone_does_not_fix_an_empty_nested_array() {
        let module = parse_from_str("type A: {} a: A value = *(*(), *(a))").unwrap();
        assert!(matches!(
            check_bindings(&module),
            Err(CheckError::CannotInferArrayElement { .. })
        ));
    }

    #[test]
    fn a_match_pattern_cannot_supply_the_type_of_an_unresolved_input() {
        let module = parse_from_str(
            "type A: {}
             a: A
             make<T>: [] T
             same<T>: [T, T] T
             value = same(?(make())[[hit: A] hit], a)",
        )
        .unwrap();
        assert!(matches!(
            check_bindings(&module),
            Err(CheckError::CannotInferTypeArgument { parameter, .. }) if parameter.as_ref() == "T"
        ));
    }

    #[test]
    fn a_deferred_match_checks_every_alternative_of_its_resolved_input() {
        let module = parse_from_str(
            "type A: {} type B: {}
             ab: A | B
             identity<T>: [T] T
             value = ?(identity(ab))[[hit: A] hit]",
        )
        .unwrap();
        assert!(matches!(
            check_bindings(&module),
            Err(CheckError::UncoveredMatchInputs { inputs, .. }) if inputs == ["B"]
        ));
    }

    #[test]
    fn an_expected_match_result_is_required_of_every_reachable_branch() {
        let module = parse_from_str(
            "type A: {} type B: {}
             ab: A | B
             a: A
             make<T>: [] T
             same<T>: [T, T] T
             value = same(?(ab)[[x: A] make(), [y: B] make()], a)",
        )
        .unwrap();
        let checked = check_bindings(&module).unwrap();
        assert_eq!(checked.bindings[4].ty(), checked.bindings[1].ty());
    }

    #[test]
    fn a_required_match_result_does_not_choose_the_input_type() {
        let module = parse_from_str(
            "type A: {} type B: {} type Z: {}
             toZ: [A] Z
             make<T>: [] T
             mapA<T> = [value: T] ?(value)[[hit: A] toZ(hit), [rest] rest]
             value = mapA(make()): B",
        )
        .unwrap();
        assert!(matches!(
            check_bindings(&module),
            Err(CheckError::CannotInferTypeArgument { parameter, .. }) if parameter.as_ref() == "T"
        ));
    }

    #[test]
    fn requirements_from_a_call_and_a_callback_resolve_before_the_union_remainder() {
        let module = parse_from_str(
            "type A: {}
             a: A
             id<T>: [T] T
             consume: [A] A
             applyRest<T, R>: [A | T, [T] R] R
             value = consume(applyRest(a, id<_>))",
        )
        .unwrap();
        let checked = check_bindings(&module).unwrap();
        assert_eq!(checked.bindings[4].ty(), checked.bindings[0].ty());
    }

    #[test]
    fn a_fixed_union_arm_can_eliminate_an_expected_function_type() {
        let module = parse_from_str(
            "type A: {} type B: {}
             pick<T>: [A | T] A
             expected: ([A] A) | ([B] A)
             value = pick<_>: ([A] A) | ([B] A)",
        )
        .unwrap();
        let checked = check_bindings(&module).unwrap();
        assert_eq!(checked.bindings[2].ty(), checked.bindings[1].ty());
    }

    #[test]
    fn a_callback_can_return_an_outer_parameter_through_forward_local_references() {
        let module = parse_from_str(
            "type A: {} type B: {}
             a: A
             b: B
             apply<I, J, O>: [[I] [J] O, I, J] O
             value = apply([x] [y] (result) { result = alias alias = x }, a, b)",
        )
        .unwrap();
        let checked = check_bindings(&module).unwrap();
        assert_eq!(checked.bindings[3].ty(), checked.bindings[0].ty());
    }

    #[test]
    fn a_requirement_at_a_use_site_cannot_solve_a_separate_binding() {
        let module = parse_from_str(
            "type A: {}
             make<T>: [] T
             consume: [A] A
             unresolved = make()
             value = consume(unresolved)",
        )
        .unwrap();
        assert!(matches!(
            check_bindings(&module),
            Err(CheckError::CannotInferTypeArgument { parameter, .. }) if parameter.as_ref() == "T"
        ));
    }

    #[test]
    fn a_union_ascription_can_select_the_only_compatible_callback_or_call_result() {
        let module = parse_from_str(
            "type A: {} type B: {} type Box<T>: {}
             make<T>: [] Box<T>
             callback: ([A] A) | ([A, A] A)
             sameType: ([A] B) | ([B] B)
             boxOrB: Box<A> | B
             one = ([x] x): ([A] A) | ([A, A] A)
             same = ([x] x): ([A] B) | ([B] B)
             boxed = make(): Box<A> | B",
        )
        .unwrap();
        let checked = check_bindings(&module).unwrap();
        assert_eq!(checked.bindings[4].ty(), checked.bindings[1].ty());
        assert_eq!(checked.bindings[5].ty(), checked.bindings[2].ty());
        assert_eq!(checked.bindings[6].ty(), checked.bindings[3].ty());
    }

    #[test]
    fn a_typed_array_item_can_eliminate_a_union_alternative_for_the_whole_array() {
        let module = parse_from_str(
            "type A: {} type B: {}
             a: A
             expected: **A | **B
             nested = *(*(), *(a)): **A | **B",
        )
        .unwrap();
        let checked = check_bindings(&module).unwrap();
        assert_eq!(checked.bindings[2].ty(), checked.bindings[1].ty());
    }

    #[test]
    fn an_expected_union_does_not_choose_between_equally_compatible_callbacks() {
        let module = parse_from_str(
            "type A: {} type B: {}
             value = ([x] x): ([A] A) | ([B] B)",
        )
        .unwrap();
        assert!(matches!(
            check_bindings(&module),
            Err(CheckError::CannotInferParameter { name, .. }) if name.as_ref() == "x"
        ));
    }

    #[test]
    fn a_forward_reference_is_solved_from_its_own_definition() {
        let module = parse_from_str(
            "type A: {}
             a: A
             make<T>: [] T
             apply<I, O>: [[I] O, I] O
             consume: [A] A
             value = consume(apply(id<_>, make()))
             id<T> = [x: T] x",
        )
        .unwrap();
        let checked = check_bindings(&module).unwrap();
        assert_eq!(checked.bindings[4].ty(), checked.bindings[0].ty());
    }

    #[test]
    fn a_scope_and_a_reachable_branch_can_solve_nested_calls() {
        let module = parse_from_str(
            "type A: {}
             a: A
             id<T>: [T] T
             make<T>: [] T
             apply<I, O>: [[I] O, I] O
             consume: [A] A
             scoped = (localConsume(apply(id<_>, make()))) { localConsume = consume }
             branched = ?(a)[[x] consume(apply(id<_>, make()))]",
        )
        .unwrap();
        let checked = check_bindings(&module).unwrap();
        assert_eq!(checked.bindings[5].ty(), checked.bindings[0].ty());
        assert_eq!(checked.bindings[6].ty(), checked.bindings[0].ty());
    }

    #[test]
    fn a_requirement_in_the_body_cannot_solve_a_local_binding() {
        let module = parse_from_str(
            "type A: {}
             make<T>: [] T
             consume: [A] A
             value = (consume(local)) { local = make() }",
        )
        .unwrap();
        assert!(matches!(
            check_bindings(&module),
            Err(CheckError::CannotInferTypeArgument { parameter, .. }) if parameter.as_ref() == "T"
        ));
    }

    #[test]
    fn local_definitions_use_each_others_signatures_without_recursively_checking_their_bodies() {
        for definitions in [
            "first = [x] second(x) second = [x: Item] (first(x): Item)",
            "second = [x: Item] (first(x): Item) first = [x] second(x)",
        ] {
            let module = parse_from_str(&format!(
                "type Item: {{}} item: Item result = (first(item)) {{ {definitions} }}"
            ))
            .unwrap();
            let checked = check_bindings(&module).unwrap();
            assert_eq!(checked.bindings[1].ty(), checked.bindings[0].ty());
        }
    }

    #[test]
    fn a_scoped_generic_definition_is_used_at_each_call_site() {
        let module = parse_from_str(
            "type A: {} type B: {}
             a: A
             b: B
             expected: *(A | B)
             value = (*(local(a), local(b))) {
                 local<T> = [x: T] x
             }",
        )
        .unwrap();
        let checked = check_bindings(&module).unwrap();
        assert_eq!(checked.bindings[3].ty(), checked.bindings[2].ty());
    }

    #[test]
    fn scoped_higher_order_recursion_uses_incomplete_signatures() {
        for definitions in [
            "f = [x] (g(x)(x): Item) g = [x: Item] [y] f(y)",
            "g = [x: Item] [y] f(y) f = [x] (g(x)(x): Item)",
            "f<T> = [x] (g<T>(x)(x): T) g<T> = [x: T] [y] f<T>(y)",
            "f = [x] (g(x)(x): Item) g = (inner) { inner = [x: Item] [y] f(y) }",
        ] {
            let module = parse_from_str(&format!(
                "type Item: {{}} item: Item value = (f(item)) {{ {definitions} }}"
            ))
            .unwrap();
            let checked = check_bindings(&module).unwrap();
            assert_eq!(checked.bindings[1].ty(), checked.bindings[0].ty());
        }
    }

    #[test]
    fn a_use_in_the_enclosing_body_cannot_determine_a_scoped_cycle() {
        let module = parse_from_str(
            "type Item: {} item: Item use: [[Item] Item] Item
             value = (use(f)) { f = [x] g(x) g = [x: Item] f(x) }",
        )
        .unwrap();
        assert!(matches!(
            check_bindings(&module),
            Err(CheckError::CannotInferCycle { .. })
        ));
    }

    #[test]
    fn an_independently_inferred_local_value_can_constrain_the_rest_of_the_body() {
        let module = parse_from_str(
            "type A: {}
             a: A
             identity<T>: [T] T
             apply<I, O>: [[I] O, I] O
             value = (apply(identity<_>, local)) { local = identity(a) }",
        )
        .unwrap();
        let checked = check_bindings(&module).unwrap();
        assert_eq!(checked.bindings[3].ty(), checked.bindings[0].ty());
    }

    #[test]
    fn an_independent_local_definition_can_wait_for_a_captured_parameter() {
        let module = parse_from_str(
            "type A: {}
             identity<T>: [T] T
             touch: [A] A
             expected: [A] *A
             value = [x] (*(local, touch(x))) { local = identity(x) }",
        )
        .unwrap();
        let checked = check_bindings(&module).unwrap();
        assert_eq!(checked.bindings[3].ty(), checked.bindings[2].ty());
    }

    #[test]
    fn an_independent_local_definition_can_constrain_a_capture_from_its_own_body() {
        let module = parse_from_str(
            "type A: {} identity<T>: [T] T
             expected: [A] A
             value = [x] (result) { result = identity(x): A }",
        )
        .unwrap();
        let checked = check_bindings(&module).unwrap();
        assert_eq!(checked.bindings[2].ty(), checked.bindings[1].ty());
    }
}
