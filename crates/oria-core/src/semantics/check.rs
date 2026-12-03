use super::{
    BindingType, BindingTypes, ResolveError, Type, TypeTarget, ValueReference,
    resolve_binding_types, resolve_values,
};
use crate::{Cursor, syntax};
use std::{error::Error, fmt, slice};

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
    Unsupported {
        construct: &'static str,
        cursor: Option<Cursor>,
    },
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

/// Infer the types of bindings defined as names, calls, or parenthesized expressions in one module.
pub fn check_bindings(module: &syntax::Module) -> Result<BindingTypes, CheckError> {
    let mut types = resolve_binding_types(module).map_err(CheckError::Resolve)?;
    let values = resolve_values(module).map_err(CheckError::Resolve)?;
    let mut declared = std::mem::take(&mut types.bindings).into_iter();
    let mut definitions = values.definitions.iter();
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
            syntax::BindingBody::Declaration(_) => State::Typed(
                declared
                    .next()
                    .expect("every declaration has a resolved type")
                    .ty,
            ),
            syntax::BindingBody::Definition(expr) => {
                let definition = definitions
                    .next()
                    .expect("every definition has resolved references");
                debug_assert_eq!(definition.id.0, bindings.len());
                State::Pending {
                    expr,
                    references: &definition.references,
                }
            }
        };
        bindings.push(Binding {
            name,
            generic: parameters.as_ref().is_some_and(|params| !params.is_empty()),
            state,
        });
    }

    let mut checker = Checker {
        types: &types,
        bindings,
    };
    types.bindings = (0..checker.bindings.len())
        .map(|index| {
            let binding = &checker.bindings[index];
            let name = binding.name.as_str().into();
            let ty = if let State::Typed(ty) = &binding.state {
                ty.clone()
            } else {
                checker.infer_binding(index, binding.name.cursor)?
            };
            Ok(BindingType { name, ty })
        })
        .collect::<Result<_, CheckError>>()?;
    Ok(types)
}

struct Binding<'a> {
    name: &'a syntax::Identifier,
    generic: bool,
    state: State<'a>,
}

enum State<'a> {
    Pending {
        expr: &'a syntax::Expr,
        references: &'a [ValueReference],
    },
    Inferring,
    Typed(Type),
}

struct Checker<'a> {
    types: &'a BindingTypes,
    bindings: Vec<Binding<'a>>,
}

impl Checker<'_> {
    fn infer_binding(&mut self, index: usize, cursor: Option<Cursor>) -> Result<Type, CheckError> {
        let binding = &mut self.bindings[index];
        if binding.generic {
            return Err(CheckError::Unsupported {
                construct: "generic value bindings",
                cursor,
            });
        }
        match &binding.state {
            State::Typed(ty) => Ok(ty.clone()),
            State::Inferring => Err(CheckError::CannotInferCycle {
                name: binding.name.as_str().into(),
                cursor,
            }),
            State::Pending { expr, references } => {
                let (expr, references) = (*expr, *references);
                binding.state = State::Inferring;
                let ty = self.infer_expr(expr, &mut references.iter(), cursor)?;
                self.bindings[index].state = State::Typed(ty.clone());
                Ok(ty)
            }
        }
    }

    fn infer_expr(
        &mut self,
        expr: &syntax::Expr,
        references: &mut slice::Iter<'_, ValueReference>,
        fallback: Option<Cursor>,
    ) -> Result<Type, CheckError> {
        let cursor = expression_cursor(expr).or(fallback);
        match expr {
            syntax::Expr::Name(name) => {
                if name.type_arguments.is_some() {
                    return Err(CheckError::Unsupported {
                        construct: "value type arguments",
                        cursor,
                    });
                }
                // The name resolver visits each callee before its arguments.
                let reference = references
                    .next()
                    .expect("each name has a resolved reference");
                debug_assert_eq!(reference.cursor, name.name.cursor);
                self.infer_binding(reference.target.0, cursor)
            }
            syntax::Expr::Body(body) if body.bindings.as_ref().is_none_or(Vec::is_empty) => {
                self.infer_expr(&body.result, references, cursor)
            }
            syntax::Expr::Call { callee, arguments } => {
                let callee = self.infer_expr(callee, references, cursor)?;
                let Type::Function { parameters, result } = callee else {
                    return Err(CheckError::NotCallable {
                        actual: self.describe(&callee),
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
                for (expected, argument) in parameters.iter().zip(arguments) {
                    let cursor = expression_cursor(argument).or(cursor);
                    let actual = self.infer_expr(argument, references, cursor)?;
                    if *expected != actual {
                        if has_union(expected) || has_union(&actual) {
                            return Err(CheckError::Unsupported {
                                construct: "union compatibility",
                                cursor,
                            });
                        }
                        return Err(CheckError::TypeMismatch {
                            expected: self.describe(expected),
                            actual: self.describe(&actual),
                            cursor,
                        });
                    }
                }
                Ok(*result)
            }
            _ => Err(CheckError::Unsupported {
                construct: "this expression",
                cursor,
            }),
        }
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
        _ => None,
    }
}

fn has_union(ty: &Type) -> bool {
    match ty {
        Type::Named { arguments, .. } => arguments.iter().any(has_union),
        Type::Array(item) => has_union(item),
        Type::Function { parameters, result } => {
            parameters.iter().any(has_union) || has_union(result)
        }
        Type::Union(_) => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{parse_from_str, semantics::TypeId};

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
        let typed = check_bindings(&module).unwrap();
        let width = Type::Named {
            target: TypeTarget::Declaration(TypeId(0)),
            arguments: vec![],
        };
        let canvas = Type::Named {
            target: TypeTarget::Declaration(TypeId(1)),
            arguments: vec![],
        };
        assert_eq!(
            typed.bindings,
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
