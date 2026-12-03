mod branch;
mod generic;
mod inference;
mod members;
mod tag;

use self::inference::ParameterRequirements;
pub use self::members::{CheckedTypeDefinition, MemberDeclaration, MemberId};
use self::members::{DeclaredMembers, MemberState, TypeBody, collect_members};
use super::{
    LibraryError, ModuleScope, ModuleTarget, ResolveError, Type, TypeDeclaration, TypeId,
    TypeTarget, ValueId, resolve_type, source,
    values::{ValueTarget, resolve_definition, resolve_type_body},
};
use crate::{Cursor, syntax};
use std::{
    collections::HashMap,
    error::Error,
    fmt,
    path::{Path, PathBuf},
    ptr,
};

#[derive(Debug, PartialEq, Eq)]
pub struct CheckedBindings {
    declarations: Vec<TypeDeclaration>,
    members: Vec<Option<DeclaredMembers>>,
    pub bindings: Vec<CheckedBinding>,
    pub warnings: Vec<CheckWarning>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct CheckedLibrary {
    pub files: Vec<CheckedFile>,
    bindings: CheckedBindings,
}

impl CheckedLibrary {
    pub fn warnings(&self) -> &[CheckWarning] {
        &self.bindings.warnings
    }

    pub fn binding(&self, id: ValueId) -> Option<&CheckedBinding> {
        self.bindings.binding(id)
    }

    pub fn type_declaration(&self, id: TypeId) -> Option<&TypeDeclaration> {
        self.bindings.type_declaration(id)
    }

    pub fn member_declaration(&self, id: MemberId) -> Option<&MemberDeclaration> {
        self.bindings.member_declaration(id)
    }

    pub fn type_definition(&self, id: TypeId) -> Option<&CheckedTypeDefinition> {
        self.bindings.type_definition(id)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct CheckedFile {
    pub path: PathBuf,
    pub module: CheckedModule,
}

#[derive(Debug, PartialEq, Eq)]
pub struct CheckedModule {
    pub bindings: Vec<ValueId>,
    pub modules: Vec<(Box<str>, CheckedModule)>,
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
    fn collect_warnings(&self, path: Option<&Path>, warnings: &mut Vec<CheckWarning>) {
        let children = match &self.kind {
            ExprKind::Reference(_) | ExprKind::Constructor(_) => return,
            ExprKind::Member { base: inner, .. }
            | ExprKind::Ascribed(inner)
            | ExprKind::Lambda { body: inner, .. } => {
                inner.collect_warnings(path, warnings);
                return;
            }
            ExprKind::Body { result, bindings } => {
                result.collect_warnings(path, warnings);
                for binding in bindings {
                    binding.expr.collect_warnings(path, warnings);
                }
                return;
            }
            ExprKind::Call {
                callee, arguments, ..
            } => {
                callee.collect_warnings(path, warnings);
                arguments
            }
            ExprKind::Match {
                arguments,
                branches,
                unreachable_branches,
            } => {
                for argument in arguments {
                    argument.collect_warnings(path, warnings);
                }
                warnings.extend(unreachable_branches.iter().map(|&cursor| {
                    CheckWarning::UnreachableBranch {
                        path: path.map(Path::to_path_buf),
                        cursor,
                    }
                }));
                branches
            }
            ExprKind::Array(items) => items,
        };
        for child in children {
            child.collect_warnings(path, warnings);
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
    UnreachableBranch {
        path: Option<PathBuf>,
        cursor: Option<Cursor>,
    },
}

impl fmt::Display for CheckWarning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnreachableBranch { .. } => f.write_str("unreachable match branch"),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum CheckError {
    Resolve(ResolveError),
    InFile {
        path: PathBuf,
        cause: Box<CheckError>,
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
    UnknownTagArgument {
        name: Box<str>,
        cursor: Option<Cursor>,
    },
    NotTag {
        name: Box<str>,
        cursor: Option<Cursor>,
    },
    DuplicateTagArgument {
        name: Box<str>,
        cursor: Option<Cursor>,
    },
    MissingTagArgument {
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
        if let Self::InFile { cause, .. } = self {
            return cause.needs_expected_type();
        }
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
            Self::InFile { path, cause } => write!(f, "{}: {cause}", path.display()),
            Self::CannotInferCycle { name, .. } => {
                write!(f, "cannot infer the type of {name:?} through a cycle")
            }
            Self::NotCallable { actual, .. } => write!(f, "cannot call a value of type {actual}"),
            Self::UnknownMember { owner, name, .. } => {
                write!(f, "type {owner} has no member {name:?}")
            }
            Self::UnknownTagArgument { name, .. } => write!(f, "unknown tag argument {name:?}"),
            Self::NotTag { name, .. } => write!(f, "{name:?} is not marked with @tag"),
            Self::DuplicateTagArgument { name, .. } => write!(f, "duplicate tag argument {name:?}"),
            Self::MissingTagArgument { name, .. } => write!(f, "missing tag argument {name:?}"),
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
            Self::InFile { cause, .. } => Some(cause),
            _ => None,
        }
    }
}

/// Check binding definitions in one module.
pub fn check_bindings(module: &syntax::Module) -> Result<CheckedBindings, CheckError> {
    let mut declarations = Vec::new();
    let scope = ModuleScope::collect(module, &HashMap::new(), &mut declarations)
        .map_err(CheckError::Resolve)?;
    let (bindings, _) = check_modules(&[module], &mut [scope], declarations, &[])?;
    Ok(bindings)
}

/// Check bindings in the entry file and each file it imports within the library root.
pub fn check_library(root: &Path, entry: &Path) -> Result<CheckedLibrary, LibraryError> {
    let sources = source::load(root, entry)?;
    let mut declarations = Vec::new();
    let mut scopes = Vec::new();
    for source in &sources {
        scopes.push(
            ModuleScope::collect(&source.module, &source.imports, &mut declarations).map_err(
                |cause| LibraryError::Resolve {
                    path: source.path.clone(),
                    cause,
                },
            )?,
        );
    }
    let modules: Vec<_> = sources.iter().map(|source| &source.module).collect();
    let paths: Vec<_> = sources.iter().map(|source| source.path.as_path()).collect();
    let (bindings, checked_modules) = check_modules(&modules, &mut scopes, declarations, &paths)
        .map_err(|error| {
            let CheckError::InFile { path, cause } = error else {
                unreachable!("library errors have a source file");
            };
            match *cause {
                CheckError::Resolve(cause) => LibraryError::Resolve { path, cause },
                _ => LibraryError::Check { path, cause },
            }
        })?;
    let files = sources
        .into_iter()
        .zip(checked_modules)
        .map(|(source, module)| CheckedFile {
            path: source.path,
            module,
        })
        .collect();
    Ok(CheckedLibrary { files, bindings })
}

fn check_modules<'a>(
    modules: &[&'a syntax::Module],
    scopes: &mut [ModuleScope<'a>],
    declarations: Vec<TypeDeclaration>,
    paths: &[&Path],
) -> Result<(CheckedBindings, Vec<CheckedModule>), CheckError> {
    let mut next_id = 0;
    for (file, (module, scope)) in modules.iter().zip(scopes.iter_mut()).enumerate() {
        scope
            .register_values(module, &mut next_id)
            .map_err(|cause| in_file(CheckError::Resolve(cause), paths.get(file).copied()))?;
    }
    let mut bindings = Vec::new();
    let mut members: Vec<_> = (0..declarations.len()).map(|_| None).collect();
    let mut checked_modules = Vec::new();
    for (file, (module, scope)) in modules.iter().zip(scopes.iter()).enumerate() {
        checked_modules.push(
            collect_bindings(
                module,
                scope,
                scopes,
                &declarations,
                file,
                &mut bindings,
                &mut members,
            )
            .map_err(|cause| in_file(CheckError::Resolve(cause), paths.get(file).copied()))?,
        );
    }
    let mut value_targets = HashMap::new();
    for member in members.iter().flatten() {
        if let MemberState::Pending(body) = member {
            resolve_type_body(
                body.constructor,
                body.bindings,
                body.scope,
                scopes,
                &mut next_id,
                |name, target| {
                    value_targets.insert(ptr::from_ref(name), target);
                },
            )
            .map_err(|cause| in_file(CheckError::Resolve(cause), paths.get(body.file).copied()))?;
        }
    }
    for binding in &bindings {
        if let State::Pending(expr) = binding.state {
            resolve_definition(expr, binding.scope, scopes, &mut next_id, |name, target| {
                value_targets.insert(ptr::from_ref(name), target);
            })
            .map_err(|cause| {
                in_file(CheckError::Resolve(cause), paths.get(binding.file).copied())
            })?;
        }
    }
    let mut checker = Checker {
        declarations: &declarations,
        members,
        scope: &scopes[0],
        file_scopes: scopes,
        paths,
        current_file: 0,
        type_parameters: &[],
        bindings,
        local_bindings: HashMap::new(),
        value_targets,
        local_types: HashMap::new(),
        parameter_requirements: HashMap::new(),
    };
    for index in 0..checker.members.len() {
        if let Some(MemberState::Pending(body)) = &checker.members[index] {
            checker.check_type_definition(TypeId(index), body.name.cursor)?;
        }
    }
    for index in 0..checker.bindings.len() {
        let binding = &checker.bindings[index];
        if matches!(binding.state, State::Pending(_)) {
            let path = paths.get(binding.file).copied();
            checker
                .infer_binding(ValueId(index), binding.name.cursor)
                .map_err(|error| in_file(error, path))?;
        }
    }
    // Inference may check an expression more than once. Report only the final trees.
    let mut warnings = Vec::new();
    for binding in &checker.bindings {
        if let State::Checked(expr) = &binding.state {
            expr.collect_warnings(paths.get(binding.file).copied(), &mut warnings);
        }
    }
    for state in checker.members.iter().flatten() {
        if let MemberState::Checked(members) = state
            && let Some(definition) = &members.definition
        {
            for binding in &definition.bindings {
                binding
                    .expr
                    .collect_warnings(paths.get(members.file).copied(), &mut warnings);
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
    Ok((
        CheckedBindings {
            declarations,
            members,
            bindings,
            warnings,
        },
        checked_modules,
    ))
}

fn collect_bindings<'a, 's>(
    module: &'a syntax::Module,
    scope: &'s ModuleScope<'a>,
    files: &'s [ModuleScope<'a>],
    declarations: &[TypeDeclaration],
    file: usize,
    bindings: &mut Vec<Binding<'a, 's>>,
    members: &mut [Option<MemberState<'a, 's>>],
) -> Result<CheckedModule, ResolveError> {
    let mut checked = CheckedModule {
        bindings: vec![],
        modules: vec![],
    };
    for item in &module.items {
        match &item.item {
            syntax::ModuleItem::TypeDeclaration {
                name,
                parameters,
                constructor,
                members: declared,
            } => {
                let id = scope.types[name.as_str()].target;
                let parameters = parameters.as_deref().unwrap_or_default();
                members[id.0] = Some(MemberState::Checked(DeclaredMembers {
                    file,
                    native_constructor: constructor
                        .as_ref()
                        .map(|inputs| {
                            inputs
                                .iter()
                                .map(|input| {
                                    resolve_type(
                                        &input.item,
                                        parameters,
                                        scope,
                                        declarations,
                                        files,
                                    )
                                })
                                .collect::<Result<Vec<_>, _>>()
                        })
                        .transpose()?,
                    members: collect_members(parameters, declared, scope, files, declarations)?,
                    definition: None,
                }));
            }
            syntax::ModuleItem::TypeDefinition {
                name,
                parameters,
                constructor,
                bindings,
            } => {
                let id = scope.types[name.as_str()].target;
                members[id.0] = Some(MemberState::Pending(TypeBody {
                    name,
                    type_parameters: parameters.as_deref().unwrap_or_default(),
                    constructor,
                    bindings,
                    scope,
                    file,
                }));
            }
            syntax::ModuleItem::Binding {
                name,
                body,
                parameters,
            } => {
                let parameters = parameters.as_deref().unwrap_or_default();
                let ValueTarget::Binding(id) = scope.values[name.as_str()].target else {
                    unreachable!("a binding has a binding target");
                };
                debug_assert_eq!(id.0, bindings.len());
                let state = match body {
                    syntax::BindingBody::Declaration(ty) => {
                        State::Declared(resolve_type(ty, parameters, scope, declarations, files)?)
                    }
                    syntax::BindingBody::Definition(expr) => State::Pending(expr),
                };
                bindings.push(Binding {
                    name,
                    parameters,
                    enclosing_type_parameters: &[],
                    scope,
                    file,
                    state,
                });
                checked.bindings.push(id);
            }
            syntax::ModuleItem::Module { name, body } => {
                let ModuleTarget::Inline(child) = &scope.modules[name.as_str()].target else {
                    unreachable!("an inline module has an inline scope");
                };
                checked.modules.push((
                    name.as_str().into(),
                    collect_bindings(body, child, files, declarations, file, bindings, members)?,
                ));
            }
            _ => {}
        }
    }
    Ok(checked)
}

fn in_file(error: CheckError, path: Option<&Path>) -> CheckError {
    if let Some(path) = path
        && !matches!(error, CheckError::InFile { .. })
    {
        return CheckError::InFile {
            path: path.into(),
            cause: Box::new(error),
        };
    }
    error
}

struct Binding<'a, 's> {
    name: &'a syntax::Identifier,
    parameters: &'a [syntax::TypeParameter],
    enclosing_type_parameters: &'a [syntax::TypeParameter],
    scope: &'s ModuleScope<'a>,
    file: usize,
    state: State<'a>,
}

enum State<'a> {
    Pending(&'a syntax::Expr),
    Inferring,
    Declared(Type),
    Checked(TypedExpr),
}

struct Checker<'a, 's> {
    declarations: &'s [TypeDeclaration],
    members: Vec<Option<MemberState<'a, 's>>>,
    scope: &'s ModuleScope<'a>,
    file_scopes: &'s [ModuleScope<'a>],
    paths: &'s [&'s Path],
    current_file: usize,
    type_parameters: &'a [syntax::TypeParameter],
    bindings: Vec<Binding<'a, 's>>,
    local_bindings: HashMap<ValueId, Binding<'a, 's>>,
    value_targets: HashMap<*const syntax::Identifier, ValueTarget<'a>>,
    local_types: HashMap<ValueId, Type>,
    parameter_requirements: HashMap<ValueId, ParameterRequirements>,
}

impl<'a, 's> Checker<'a, 's> {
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

    fn infer_binding(&mut self, id: ValueId, cursor: Option<Cursor>) -> Result<Type, CheckError> {
        let binding = self.binding_mut(id);
        if !binding.parameters.is_empty() {
            return Err(CheckError::Unsupported {
                construct: "generic value bindings",
                cursor,
            });
        }
        match &binding.state {
            State::Declared(ty) => Ok(ty.clone()),
            State::Checked(expr) => Ok(expr.ty.clone()),
            State::Inferring => Err(CheckError::CannotInferCycle {
                name: binding.name.as_str().into(),
                cursor,
            }),
            State::Pending(expr) => {
                let expr = *expr;
                let scope = binding.scope;
                let file = binding.file;
                let type_parameters = binding.enclosing_type_parameters;
                let definition_cursor = binding.name.cursor;
                binding.state = State::Inferring;
                let previous_scope = std::mem::replace(&mut self.scope, scope);
                let previous_file = std::mem::replace(&mut self.current_file, file);
                let previous_parameters =
                    std::mem::replace(&mut self.type_parameters, type_parameters);
                let path = self.paths.get(file).copied();
                let result = self.infer_expr(expr, None, definition_cursor);
                self.scope = previous_scope;
                self.current_file = previous_file;
                self.type_parameters = previous_parameters;
                match result {
                    Ok(checked) => {
                        let ty = checked.ty.clone();
                        self.binding_mut(id).state = State::Checked(checked);
                        Ok(ty)
                    }
                    Err(error) => {
                        self.binding_mut(id).state = State::Pending(expr);
                        Err(in_file(error, path))
                    }
                }
            }
        }
    }

    fn infer_expr(
        &mut self,
        expr: &'a syntax::Expr,
        expected: Option<&Type>,
        fallback: Option<Cursor>,
    ) -> Result<TypedExpr, CheckError> {
        let cursor = expression_cursor(expr).or(fallback);
        let actual = match expr {
            syntax::Expr::Member { base, name }
                if !self.value_targets.contains_key(&ptr::from_ref(&name.name)) =>
            {
                self.infer_member(base, name, cursor)?
            }
            syntax::Expr::Name(name) | syntax::Expr::Member { name, .. } => {
                if name.type_arguments.is_some() {
                    return Err(CheckError::Unsupported {
                        construct: "value type arguments",
                        cursor,
                    });
                }
                let id = match self.value_targets[&ptr::from_ref(&name.name)] {
                    ValueTarget::Binding(id) => id,
                    ValueTarget::Constructor {
                        id,
                        type_parameters: parameters,
                        ..
                    } => {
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
                            self.infer_binding(id, cursor)?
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
            syntax::Expr::Tag(tag) => self.infer_tag(tag, expected, cursor)?,
            syntax::Expr::Lambda(lambda) => self.infer_lambda(lambda, expected, cursor)?,
            syntax::Expr::Match {
                arguments,
                branches,
            } => self.infer_match(arguments, branches, expected, cursor)?,
            syntax::Expr::Call { callee, arguments } => {
                if let syntax::Expr::Name(name) | syntax::Expr::Member { name, .. } =
                    callee.as_ref()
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
                        ValueTarget::Constructor {
                            id,
                            type_parameters: parameters,
                            ..
                        } if !parameters.is_empty() || name.type_arguments.is_some() => {
                            let constructor = self.constructor(id, parameters, cursor)?;
                            Some(self.infer_instantiated_call(
                                constructor,
                                parameters,
                                name,
                                arguments.iter(),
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
                let callee = self.infer_expr(callee, None, cursor)?;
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
            _ => {
                return Err(CheckError::Unsupported {
                    construct: "this expression",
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
        resolve_type(
            ty,
            self.type_parameters,
            self.scope,
            self.declarations,
            self.file_scopes,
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
        let Some(bindings) = body
            .bindings
            .as_deref()
            .filter(|bindings| !bindings.is_empty())
        else {
            return self.infer_expr(&body.result, expected, cursor);
        };
        let (result, bindings) = self.with_local_bindings(bindings, |checker| {
            checker.infer_expr(&body.result, expected, cursor)
        })?;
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
            self.local_bindings.insert(
                id,
                Binding {
                    name: &binding.name,
                    parameters: binding.parameters.as_deref().unwrap_or_default(),
                    enclosing_type_parameters: self.type_parameters,
                    scope: self.scope,
                    file: self.current_file,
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
        let (expected_parameters, expected_result) = match expected {
            Some(Type::Function { parameters, result }) => {
                if parameters.len() != lambda.parameters.len() {
                    return Err(CheckError::ArgumentCount {
                        expected: parameters.len(),
                        actual: lambda.parameters.len(),
                        cursor,
                    });
                }
                (parameters.as_slice(), Some(result.as_ref()))
            }
            _ => (&[][..], None),
        };

        let mut parameters = Vec::new();
        let mut parameter_types = Vec::new();
        for (index, parameter) in lambda.parameters.iter().enumerate() {
            let parameter = &parameter.item;
            let expected = expected_parameters.get(index);
            let cursor = parameter.name.cursor.or(cursor);
            let ty = if let Some(annotation) = &parameter.ty {
                let ty = self.resolve_annotation(annotation)?;
                if let Some(expected) = expected
                    && !same_type(&ty, expected)
                {
                    return Err(CheckError::TypeMismatch {
                        expected: self.describe(expected),
                        actual: self.describe(&ty),
                        cursor,
                    });
                }
                Some(ty)
            } else {
                expected.cloned()
            };
            parameters.push(self.local_id(&parameter.name));
            parameter_types.push(ty);
        }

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
        if let Some(Type::Array(element)) = expected {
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
            Type::Union(items) => list(items, " | "),
        }
    }
}

fn expression_cursor(expr: &syntax::Expr) -> Option<Cursor> {
    match expr {
        syntax::Expr::Name(name) | syntax::Expr::Member { name, .. } => name.name.cursor,
        syntax::Expr::Call { callee, .. } => expression_cursor(callee),
        syntax::Expr::Body(body) => expression_cursor(&body.result),
        syntax::Expr::Ascribed { expr, .. } => expression_cursor(expr),
        syntax::Expr::Tag(tag) => tag.name.as_slice().last().and_then(|name| name.cursor),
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
    fn qualified_values_and_constructors_must_be_exported() {
        let declarations = "module ui { type Panel = [] {} local = Panel() @export panel = local }";
        let exported = parse_from_str(&format!("{declarations} panel = ui.panel")).unwrap();
        assert!(check_bindings(&exported).is_ok());

        for (expression, private) in [("ui.local", "local"), ("ui.Panel()", "Panel")] {
            let module = parse_from_str(&format!("{declarations} panel = {expression}")).unwrap();
            assert!(matches!(
                check_bindings(&module),
                Err(CheckError::Resolve(ResolveError::PrivateName { name, .. }))
                    if name.as_ref() == private
            ));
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
