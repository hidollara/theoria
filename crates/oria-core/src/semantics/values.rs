use super::ResolveError;
use crate::{Cursor, syntax};
use std::collections::{HashMap, hash_map::Entry};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ValueId(pub(super) usize);

#[derive(Debug, PartialEq, Eq)]
pub struct ValueDeclaration {
    pub name: Box<str>,
    pub cursor: Option<Cursor>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct ValueReference {
    pub target: ValueId,
    pub cursor: Option<Cursor>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct ValueDefinition {
    pub id: ValueId,
    pub references: Vec<ValueReference>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Values {
    declarations: Vec<ValueDeclaration>,
    pub definitions: Vec<ValueDefinition>,
}

impl Values {
    pub fn declaration(&self, id: ValueId) -> Option<&ValueDeclaration> {
        self.declarations.get(id.0)
    }
}

/// Resolve unqualified value names in one module's binding definitions.
/// Lambda parameters and local bindings each introduce names in their own scope.
pub fn resolve_values(module: &syntax::Module) -> Result<Values, ResolveError> {
    resolve_values_with(module, |_, _| {})
}

pub(super) fn resolve_values_with(
    module: &syntax::Module,
    mut on_name: impl FnMut(&syntax::Identifier, ValueId),
) -> Result<Values, ResolveError> {
    let mut resolver = Resolver {
        declarations: Vec::new(),
        scopes: vec![HashMap::new()],
        on_name: &mut on_name,
    };
    let mut definitions = Vec::new();
    for item in &module.items {
        if let syntax::ModuleItem::Binding { name, body, .. } = &item.item {
            let id = resolver.declare(name)?;
            if let syntax::BindingBody::Definition(expr) = body {
                definitions.push((id, expr));
            }
        }
    }
    let definitions = definitions
        .into_iter()
        .map(|(id, expr)| {
            let mut references = Vec::new();
            resolver.resolve(expr, &mut references)?;
            Ok(ValueDefinition { id, references })
        })
        .collect::<Result<_, _>>()?;
    Ok(Values {
        declarations: resolver.declarations,
        definitions,
    })
}

struct Resolver<'a, 'callback> {
    declarations: Vec<ValueDeclaration>,
    scopes: Vec<HashMap<&'a str, ValueId>>,
    on_name: &'callback mut dyn FnMut(&syntax::Identifier, ValueId),
}

impl<'a> Resolver<'a, '_> {
    fn declare(&mut self, name: &'a syntax::Identifier) -> Result<ValueId, ResolveError> {
        let scope = self
            .scopes
            .last_mut()
            .expect("a resolver has a module scope");
        let Entry::Vacant(entry) = scope.entry(name.as_str()) else {
            return Err(ResolveError::DuplicateValue {
                name: name.as_str().into(),
                cursor: name.cursor,
            });
        };
        let id = ValueId(self.declarations.len());
        entry.insert(id);
        self.declarations.push(ValueDeclaration {
            name: name.as_str().into(),
            cursor: name.cursor,
        });
        (self.on_name)(name, id);
        Ok(id)
    }

    fn resolve(
        &mut self,
        expr: &'a syntax::Expr,
        references: &mut Vec<ValueReference>,
    ) -> Result<(), ResolveError> {
        match expr {
            syntax::Expr::Name(reference) => {
                let name = &reference.name;
                let target = self
                    .scopes
                    .iter()
                    .rev()
                    .find_map(|scope| scope.get(name.as_str()))
                    .copied()
                    .ok_or_else(|| ResolveError::UnknownValue {
                        name: name.as_str().into(),
                        cursor: name.cursor,
                    })?;
                references.push(ValueReference {
                    target,
                    cursor: name.cursor,
                });
                (self.on_name)(name, target);
            }
            syntax::Expr::Member { base, .. } | syntax::Expr::Ascribed { expr: base, .. } => {
                self.resolve(base, references)?;
            }
            syntax::Expr::Call { callee, arguments } => {
                self.resolve(callee, references)?;
                for argument in arguments {
                    self.resolve(argument, references)?;
                }
            }
            syntax::Expr::Array(items) => {
                for item in items {
                    self.resolve(item, references)?;
                }
            }
            syntax::Expr::Tag(tag) => {
                for argument in &tag.arguments {
                    self.resolve(&argument.value, references)?;
                }
                for child in tag.children.iter().flatten() {
                    self.resolve(child, references)?;
                }
            }
            syntax::Expr::Body(body) => {
                if let Some(bindings) = &body.bindings {
                    self.scopes.push(HashMap::new());
                    for binding in bindings {
                        self.declare(&binding.item.name)?;
                    }
                    for binding in bindings {
                        self.resolve(&binding.item.expr, references)?;
                    }
                    self.resolve(&body.result, references)?;
                    self.scopes.pop();
                } else {
                    self.resolve(&body.result, references)?;
                }
            }
            syntax::Expr::Lambda(lambda) => self.resolve_lambda(lambda, references)?,
            syntax::Expr::Match {
                arguments,
                branches,
            } => {
                for argument in arguments {
                    self.resolve(argument, references)?;
                }
                for branch in branches {
                    self.resolve_lambda(branch, references)?;
                }
            }
            syntax::Expr::Literal(_) => {}
        }
        Ok(())
    }

    fn resolve_lambda(
        &mut self,
        lambda: &'a syntax::Lambda,
        references: &mut Vec<ValueReference>,
    ) -> Result<(), ResolveError> {
        self.scopes.push(HashMap::new());
        for parameter in &lambda.parameters {
            self.declare(&parameter.item.name)?;
        }
        self.resolve(&lambda.body, references)?;
        self.scopes.pop();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse_from_str;

    #[test]
    fn a_value_reference_can_point_to_a_later_declaration() {
        let input = parse_from_str("width = source\nsource: Width").unwrap();
        let values = resolve_values(&input).unwrap();
        assert_eq!(
            values.definitions,
            vec![ValueDefinition {
                id: ValueId(0),
                references: vec![ValueReference {
                    target: ValueId(1),
                    cursor: Some(Cursor::default().advanced("width = ".chars())),
                }],
            }]
        );
        assert_eq!(
            values.declaration(ValueId(1)).unwrap().name.as_ref(),
            "source"
        );
    }

    #[test]
    fn local_names_and_lambda_parameters_have_distinct_targets() {
        let text = "draw = [input] (result) { result = input }";
        let input = parse_from_str(text).unwrap();
        let values = resolve_values(&input).unwrap();
        assert_eq!(
            values.definitions,
            vec![ValueDefinition {
                id: ValueId(0),
                references: vec![
                    ValueReference {
                        target: ValueId(1),
                        cursor: Some(
                            Cursor::default()
                                .advanced(text[..text.rfind("input").unwrap()].chars())
                        ),
                    },
                    ValueReference {
                        target: ValueId(2),
                        cursor: Some(Cursor::default().advanced("draw = [input] (".chars())),
                    },
                ],
            }],
        );
    }

    #[test]
    fn an_unknown_value_is_reported_at_the_reference() {
        let input = parse_from_str("width = missing").unwrap();
        assert_eq!(
            resolve_values(&input),
            Err(ResolveError::UnknownValue {
                name: "missing".into(),
                cursor: Some(Cursor::default().advanced("width = ".chars())),
            })
        );
    }
}
