mod generic;

use super::{
    BindingTypes, ModuleScope, ResolveError, Type, TypeDeclaration, TypeId, TypeTarget, ValueId,
    resolve_binding_types_and_scope, resolve_type, values::resolve_values_with,
};
use crate::{Cursor, syntax};
use std::{collections::HashMap, error::Error, fmt, ptr};

#[derive(Debug, PartialEq, Eq)]
pub struct CheckedBindings {
    declarations: Vec<TypeDeclaration>,
    pub bindings: Vec<CheckedBinding>,
}

impl CheckedBindings {
    pub fn binding(&self, id: ValueId) -> Option<&CheckedBinding> {
        self.bindings.get(id.0)
    }

    pub fn type_declaration(&self, id: TypeId) -> Option<&TypeDeclaration> {
        self.declarations.get(id.0)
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

#[derive(Debug, PartialEq, Eq)]
pub enum ExprKind {
    Reference(ValueId),
    Ascribed(Box<TypedExpr>),
    Array(Vec<TypedExpr>),
    Lambda {
        parameters: Vec<ValueId>,
        body: Box<TypedExpr>,
    },
    Call {
        callee: Box<TypedExpr>,
        type_arguments: Vec<Type>,
        arguments: Vec<TypedExpr>,
    },
}

#[derive(Debug, PartialEq, Eq)]
pub enum CheckError {
    Resolve(ResolveError),
    CannotInferCycle {
        name: Box<str>,
        cursor: Option<Cursor>,
    },
    NotCallable {
        actual: String,
        cursor: Option<Cursor>,
    },
    ArgumentCount {
        expected: usize,
        actual: usize,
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
    CannotInferLambdaParameter {
        name: Box<str>,
        cursor: Option<Cursor>,
    },
    ConflictingLambdaRequirements {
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
                | Self::CannotInferLambdaParameter { .. }
                | Self::CannotInferTypeArgument { .. }
        )
    }
}

impl fmt::Display for CheckError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Resolve(cause) => cause.fmt(f),
            Self::CannotInferCycle { name, .. } => {
                write!(f, "cannot infer the type of {name:?} through a cycle")
            }
            Self::NotCallable { actual, .. } => write!(f, "cannot call a value of type {actual}"),
            Self::ArgumentCount {
                expected, actual, ..
            } => {
                write!(f, "expected {expected} arguments, got {actual}")
            }
            Self::TypeMismatch {
                expected, actual, ..
            } => {
                write!(f, "expected {expected}, got {actual}")
            }
            Self::CannotInferArrayElement { .. } => {
                f.write_str("cannot infer the element type of an empty array")
            }
            Self::CannotInferLambdaParameter { name, .. } => {
                write!(f, "cannot infer the type of lambda parameter {name:?}")
            }
            Self::ConflictingLambdaRequirements {
                name, requirements, ..
            } => {
                write!(
                    f,
                    "lambda parameter {name:?} must satisfy {}",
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
    let (mut types, scope) =
        resolve_binding_types_and_scope(module).map_err(CheckError::Resolve)?;
    let mut value_ids = HashMap::new();
    resolve_values_with(module, |name, target| {
        value_ids.insert(ptr::from_ref(name), target);
    })
    .map_err(CheckError::Resolve)?;
    let mut declared = std::mem::take(&mut types.bindings).into_iter();
    let mut bindings = Vec::new();
    for item in &module.items {
        let syntax::ModuleItem::Binding {
            name,
            body,
            parameters,
        } = &item.item
        else {
            continue;
        };
        let state = match body {
            syntax::BindingBody::Declaration(_) => State::Declared(
                declared
                    .next()
                    .expect("every declaration has a resolved type")
                    .ty,
            ),
            syntax::BindingBody::Definition(expr) => State::Pending(expr),
        };
        bindings.push(Binding {
            name,
            parameters: parameters.as_deref().unwrap_or_default(),
            state,
        });
    }

    let mut checker = Checker {
        types: &types,
        scope: &scope,
        bindings,
        value_ids,
        local_types: HashMap::new(),
        lambda_requirements: HashMap::new(),
    };
    for index in 0..checker.bindings.len() {
        let binding = &checker.bindings[index];
        if matches!(binding.state, State::Pending(_)) {
            checker.infer_binding(index, binding.name.cursor)?;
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
    Ok(CheckedBindings {
        declarations: types.declarations,
        bindings,
    })
}

struct Binding<'a> {
    name: &'a syntax::Identifier,
    parameters: &'a [syntax::TypeParameter],
    state: State<'a>,
}

enum State<'a> {
    Pending(&'a syntax::Expr),
    Inferring,
    Declared(Type),
    Checked(TypedExpr),
}

struct Checker<'a> {
    types: &'a BindingTypes,
    scope: &'a ModuleScope<'a>,
    bindings: Vec<Binding<'a>>,
    value_ids: HashMap<*const syntax::Identifier, ValueId>,
    local_types: HashMap<ValueId, Type>,
    lambda_requirements: HashMap<ValueId, Vec<Type>>,
}

impl Checker<'_> {
    fn infer_binding(&mut self, index: usize, cursor: Option<Cursor>) -> Result<Type, CheckError> {
        let binding = &mut self.bindings[index];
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
                binding.state = State::Inferring;
                match self.infer_expr(expr, None, cursor) {
                    Ok(checked) => {
                        let ty = checked.ty.clone();
                        self.bindings[index].state = State::Checked(checked);
                        Ok(ty)
                    }
                    Err(error) => {
                        self.bindings[index].state = State::Pending(expr);
                        Err(error)
                    }
                }
            }
        }
    }

    fn infer_expr(
        &mut self,
        expr: &syntax::Expr,
        expected: Option<&Type>,
        fallback: Option<Cursor>,
    ) -> Result<TypedExpr, CheckError> {
        let cursor = expression_cursor(expr).or(fallback);
        let actual = match expr {
            syntax::Expr::Name(name) => {
                if name.type_arguments.is_some() {
                    return Err(CheckError::Unsupported {
                        construct: "value type arguments",
                        cursor,
                    });
                }
                let id = self.value_ids[&ptr::from_ref(&name.name)];
                let ty = match self.local_types.get(&id) {
                    Some(ty) => ty.clone(),
                    None => {
                        if let Some(requirements) = self.lambda_requirements.get_mut(&id) {
                            let ty = expected.cloned().ok_or_else(|| {
                                CheckError::CannotInferLambdaParameter {
                                    name: name.name.as_str().into(),
                                    cursor,
                                }
                            })?;
                            requirements.push(ty.clone());
                            ty
                        } else {
                            self.infer_binding(id.0, cursor)?
                        }
                    }
                };
                TypedExpr {
                    ty,
                    kind: ExprKind::Reference(id),
                }
            }
            syntax::Expr::Body(body) if body.bindings.as_ref().is_none_or(Vec::is_empty) => {
                return self.infer_expr(&body.result, expected, cursor);
            }
            syntax::Expr::Ascribed { expr, ty } => {
                let ty = resolve_type(ty, &[], self.scope, &self.types.declarations, &[])
                    .map_err(CheckError::Resolve)?;
                let expr = self.infer_expr(expr, Some(&ty), cursor)?;
                TypedExpr {
                    ty,
                    kind: ExprKind::Ascribed(Box::new(expr)),
                }
            }
            syntax::Expr::Array(items) => self.infer_array(items, expected, cursor)?,
            syntax::Expr::Lambda(lambda) => self.infer_lambda(lambda, expected, cursor)?,
            syntax::Expr::Call { callee, arguments } => {
                if let syntax::Expr::Name(name) = callee.as_ref() {
                    let id = self.value_ids[&ptr::from_ref(&name.name)];
                    if self
                        .bindings
                        .get(id.0)
                        .is_some_and(|binding| !binding.parameters.is_empty())
                    {
                        let actual =
                            self.infer_generic_call(id, name, arguments, expected, cursor)?;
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

    fn check_each<T>(
        &mut self,
        items: impl IntoIterator<Item = T>,
        mut check: impl FnMut(&mut Self, T) -> Result<TypedExpr, CheckError>,
    ) -> Result<Vec<TypedExpr>, CheckError> {
        let mut checked = Vec::new();
        let mut pending = None;
        for item in items {
            match check(self, item) {
                Ok(expr) => checked.push(expr),
                Err(error)
                    if !self.lambda_requirements.is_empty() && error.needs_expected_type() =>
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

    fn infer_lambda(
        &mut self,
        lambda: &syntax::Lambda,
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
                let ty = resolve_type(annotation, &[], self.scope, &self.types.declarations, &[])
                    .map_err(CheckError::Resolve)?;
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
            parameters.push(self.value_ids[&ptr::from_ref(&parameter.name)]);
            parameter_types.push(ty);
        }

        for (&id, ty) in parameters.iter().zip(&parameter_types) {
            if let Some(ty) = ty {
                self.local_types.insert(id, ty.clone());
            }
        }
        let body = self.check_lambda_body(
            lambda,
            &parameters,
            &mut parameter_types,
            expected_result,
            cursor,
        );
        for id in &parameters {
            self.local_types.remove(id);
            self.lambda_requirements.remove(id);
        }
        let body = body?;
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

    fn check_lambda_body(
        &mut self,
        lambda: &syntax::Lambda,
        parameters: &[ValueId],
        parameter_types: &mut [Option<Type>],
        expected_result: Option<&Type>,
        cursor: Option<Cursor>,
    ) -> Result<TypedExpr, CheckError> {
        if parameter_types.iter().any(Option::is_none) {
            for (&id, ty) in parameters.iter().zip(parameter_types.iter()) {
                if ty.is_none() {
                    self.lambda_requirements.insert(id, Vec::new());
                }
            }
            // Discard the probe's expression. Only its requirements are used in the final check.
            if let Err(error) = self.infer_expr(&lambda.body, expected_result, cursor)
                && !error.needs_expected_type()
            {
                return Err(error);
            }
            for ((&id, ty), parameter) in parameters
                .iter()
                .zip(parameter_types)
                .zip(&lambda.parameters)
            {
                if let Some(requirements) = self.lambda_requirements.remove(&id) {
                    let ty_resolved = self.parameter_type(&parameter.item.name, requirements)?;
                    self.local_types.insert(id, ty_resolved.clone());
                    *ty = Some(ty_resolved);
                }
            }
        }
        self.infer_expr(&lambda.body, expected_result, cursor)
    }

    fn parameter_type(
        &self,
        name: &syntax::Identifier,
        requirements: Vec<Type>,
    ) -> Result<Type, CheckError> {
        let Some((first, rest)) = requirements.split_first() else {
            return Err(CheckError::CannotInferLambdaParameter {
                name: name.as_str().into(),
                cursor: name.cursor,
            });
        };
        let mut alternatives = Vec::new();
        collect_alternatives(&mut alternatives, first.clone());
        alternatives.retain(|candidate| {
            rest.iter()
                .all(|required| is_assignable(candidate, required))
        });
        match alternatives.len() {
            0 => Err(CheckError::ConflictingLambdaRequirements {
                name: name.as_str().into(),
                requirements: requirements.iter().map(|ty| self.describe(ty)).collect(),
                cursor: name.cursor,
            }),
            1 => Ok(alternatives.remove(0)),
            _ => Ok(Type::Union(alternatives)),
        }
    }

    fn infer_array(
        &mut self,
        items: &[syntax::Expr],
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
                    TypeTarget::Declaration(id) => self
                        .types
                        .type_name(*id)
                        .expect("a resolved type has a declaration")
                        .into(),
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
        syntax::Expr::Name(name) => name.name.cursor,
        syntax::Expr::Call { callee, .. } => expression_cursor(callee),
        syntax::Expr::Body(body) => expression_cursor(&body.result),
        syntax::Expr::Ascribed { expr, .. } => expression_cursor(expr),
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
            Err(CheckError::CannotInferLambdaParameter {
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
            Err(CheckError::ConflictingLambdaRequirements {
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
