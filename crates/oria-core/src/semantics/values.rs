use super::{ModuleScope, ResolveError, TypeId};
use crate::{Cursor, syntax};
use std::collections::{HashMap, hash_map::Entry};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ValueId(pub(super) usize);

#[derive(Clone, Copy)]
pub(super) enum ValueTarget<'a> {
    Binding(ValueId),
    Constructor {
        id: TypeId,
        type_parameters: &'a [syntax::TypeParameter],
        parameters: Option<&'a [syntax::Attributed<syntax::Parameter>]>,
        tagged: bool,
    },
}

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
    let mut resolver = Resolver {
        declarations: Vec::new(),
        scopes: vec![HashMap::new()],
        on_name: &mut |_, _| {},
        module: None,
        first_id: 0,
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

pub(super) fn resolve_definition<'a>(
    expr: &'a syntax::Expr,
    scope: &ModuleScope<'a>,
    files: &[ModuleScope<'a>],
    next_id: &mut usize,
    mut on_name: impl FnMut(&syntax::Identifier, ValueTarget<'a>),
) -> Result<(), ResolveError> {
    let mut resolver = Resolver {
        declarations: Vec::new(),
        scopes: vec![],
        on_name: &mut on_name,
        module: Some((scope, files)),
        first_id: *next_id,
    };
    resolver.resolve(expr, &mut Vec::new())?;
    *next_id += resolver.declarations.len();
    Ok(())
}

pub(super) fn resolve_type_body<'a>(
    parameters: &'a [syntax::Attributed<syntax::Parameter>],
    bindings: &'a [syntax::Attributed<syntax::BindingDefinition>],
    scope: &ModuleScope<'a>,
    files: &[ModuleScope<'a>],
    next_id: &mut usize,
    mut on_name: impl FnMut(&syntax::Identifier, ValueTarget<'a>),
) -> Result<(), ResolveError> {
    let mut resolver = Resolver {
        declarations: Vec::new(),
        scopes: vec![HashMap::new()],
        on_name: &mut on_name,
        module: Some((scope, files)),
        first_id: *next_id,
    };
    for parameter in parameters {
        resolver.declare(&parameter.item.name)?;
    }
    resolver.resolve_local_bindings(bindings, &mut Vec::new())?;
    *next_id += resolver.declarations.len();
    Ok(())
}

struct Resolver<'a, 'callback> {
    declarations: Vec<ValueDeclaration>,
    scopes: Vec<HashMap<&'a str, ValueId>>,
    on_name: &'callback mut dyn FnMut(&syntax::Identifier, ValueTarget<'a>),
    module: Option<(&'callback ModuleScope<'a>, &'callback [ModuleScope<'a>])>,
    first_id: usize,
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
        let id = ValueId(self.first_id + self.declarations.len());
        entry.insert(id);
        self.declarations.push(ValueDeclaration {
            name: name.as_str().into(),
            cursor: name.cursor,
        });
        (self.on_name)(name, ValueTarget::Binding(id));
        Ok(id)
    }

    fn local_value(&self, name: &str) -> Option<ValueId> {
        self.scopes
            .iter()
            .rev()
            .find_map(|scope| scope.get(name))
            .copied()
    }

    fn module_value(
        &self,
        base: &'a syntax::Expr,
        member: &syntax::Identifier,
    ) -> Result<Option<ValueTarget<'a>>, ResolveError> {
        let Some((mut scope, files)) = self.module else {
            return Ok(None);
        };
        let mut path = Vec::new();
        if !module_path(base, &mut path) {
            return Ok(None);
        }
        let head = path[0].as_str();
        if self.local_value(head).is_some() || !scope.modules.contains_key(head) {
            return Ok(None);
        }
        let origin = scope;
        for name in path {
            if scope.values.contains_key(name.as_str()) {
                return Ok(None);
            }
            scope = scope.module_at(name, files, origin)?;
        }
        let entry = scope
            .values
            .get(member.as_str())
            .ok_or_else(|| unknown_value(member))?;
        Ok(Some(
            *entry.visible_from(member, !std::ptr::eq(origin, scope))?,
        ))
    }

    fn reference(
        &mut self,
        name: &syntax::Identifier,
        target: ValueTarget<'a>,
        references: &mut Vec<ValueReference>,
    ) {
        if let ValueTarget::Binding(target) = target {
            references.push(ValueReference {
                target,
                cursor: name.cursor,
            });
        }
        (self.on_name)(name, target);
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
                    .local_value(name.as_str())
                    .map(ValueTarget::Binding)
                    .or_else(|| {
                        self.module.and_then(|(scope, _)| {
                            scope.values.get(name.as_str()).map(|entry| entry.target)
                        })
                    })
                    .ok_or_else(|| unknown_value(name))?;
                self.reference(name, target, references);
            }
            syntax::Expr::Member { base, name } => {
                if let Some(target) = self.module_value(base, &name.name)? {
                    self.reference(&name.name, target, references);
                } else {
                    self.resolve(base, references)?;
                }
            }
            syntax::Expr::Ascribed { expr, .. } => self.resolve(expr, references)?,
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
                if let Some((mut scope, files)) = self.module {
                    let (name, path) = tag.name.as_slice().split_last().expect("a tag has a name");
                    let origin = scope;
                    for module in path {
                        scope = scope.module_at(module, files, origin)?;
                    }
                    let target = scope
                        .values
                        .get(name.as_str())
                        .ok_or_else(|| unknown_value(name))?
                        .visible_from(name, !std::ptr::eq(origin, scope))?;
                    self.reference(name, *target, references);
                }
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
                    self.resolve_local_bindings(bindings, references)?;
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

    fn resolve_local_bindings(
        &mut self,
        bindings: &'a [syntax::Attributed<syntax::BindingDefinition>],
        references: &mut Vec<ValueReference>,
    ) -> Result<(), ResolveError> {
        for binding in bindings {
            self.declare(&binding.item.name)?;
        }
        for binding in bindings {
            self.resolve(&binding.item.expr, references)?;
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

fn unknown_value(name: &syntax::Identifier) -> ResolveError {
    ResolveError::UnknownValue {
        name: name.as_str().into(),
        cursor: name.cursor,
    }
}

fn module_path<'a>(expr: &'a syntax::Expr, names: &mut Vec<&'a syntax::Identifier>) -> bool {
    match expr {
        syntax::Expr::Name(name) if name.type_arguments.is_none() => names.push(&name.name),
        syntax::Expr::Member { base, name }
            if name.type_arguments.is_none() && module_path(base, names) =>
        {
            names.push(&name.name);
        }
        _ => return false,
    }
    true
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
