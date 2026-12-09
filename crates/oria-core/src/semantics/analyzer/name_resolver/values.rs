use super::scope::ChildShape;
use super::{CallArgument, ModuleScope, ResolvedDefault, ResolvedTag, ValueTarget, ValueTargets};
use crate::semantics::{
    ResolveError, ValueDeclaration, ValueDefinition, ValueId, ValueReference, Values,
};
use crate::syntax;
use std::collections::{HashMap, HashSet, hash_map::Entry};
use std::ptr;

/// Resolve unqualified value names in one module's binding definitions.
/// Lambda parameters and local bindings each introduce names in their own scope.
pub fn resolve_values(module: &syntax::Module) -> Result<Values, ResolveError> {
    let mut resolver = Resolver {
        declarations: Vec::new(),
        scopes: vec![HashMap::new()],
        targets: &mut ValueTargets::default(),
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
    Ok(Values::new(resolver.declarations, definitions))
}

pub(super) fn resolve_definition<'a>(
    expr: &'a syntax::Expr,
    scope: &ModuleScope<'a>,
    next_id: &mut usize,
    targets: &mut ValueTargets<'a>,
) -> Result<Vec<ValueReference>, ResolveError> {
    let mut resolver = Resolver {
        declarations: Vec::new(),
        scopes: vec![],
        targets,
        module: Some(scope),
        first_id: *next_id,
    };
    let mut references = Vec::new();
    let result = resolver.resolve(expr, &mut references);
    *next_id += resolver.declarations.len();
    result.map(|()| references)
}

pub(super) fn resolve_type_body<'a>(
    parameters: &'a [syntax::Attributed<syntax::Parameter>],
    bindings: &'a [syntax::Attributed<syntax::BindingDefinition>],
    scope: &ModuleScope<'a>,
    next_id: &mut usize,
    targets: &mut ValueTargets<'a>,
) -> Result<(), ResolveError> {
    let mut resolver = Resolver {
        declarations: Vec::new(),
        scopes: vec![HashMap::new()],
        targets,
        module: Some(scope),
        first_id: *next_id,
    };
    let result = (|| {
        let ids = parameters
            .iter()
            .map(|parameter| resolver.declare(&parameter.item.name))
            .collect::<Result<Vec<_>, _>>()?;
        for (parameter, &id) in parameters.iter().zip(&ids) {
            let mut attributes = default_attributes(parameter);
            if let Some(attribute) = attributes.next() {
                if let Some(duplicate) = attributes.next() {
                    return Err(ResolveError::InvalidDefault {
                        message: "duplicate @default attribute",
                        cursor: duplicate.name.cursor,
                    });
                }
                let Some(syntax::AttributeArg::Expr(default)) = &attribute.argument else {
                    return Err(ResolveError::InvalidDefault {
                        message: "@default requires an expression written as @default(= expression)",
                        cursor: attribute.name.cursor,
                    });
                };
                let mut references = Vec::new();
                resolver.resolve(default, &mut references)?;
                let referenced: HashSet<_> = references
                    .into_iter()
                    .map(|reference| reference.target)
                    .collect();
                let dependencies = ids
                    .iter()
                    .enumerate()
                    .filter_map(|(index, id)| referenced.contains(id).then_some(index))
                    .collect();
                resolver.targets.defaults.insert(
                    id,
                    ResolvedDefault {
                        expr: default,
                        dependencies,
                    },
                );
            }
        }
        resolver.resolve_local_bindings(bindings, &mut Vec::new())
    })();
    *next_id += resolver.declarations.len();
    result
}

struct Resolver<'a, 'callback> {
    declarations: Vec<ValueDeclaration>,
    scopes: Vec<HashMap<&'a str, ValueId>>,
    targets: &'callback mut ValueTargets<'a>,
    module: Option<&'callback ModuleScope<'a>>,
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
        self.targets
            .names
            .insert(ptr::from_ref(name), ValueTarget::Binding(id));
        Ok(id)
    }

    fn local_value(&self, name: &str) -> Option<ValueId> {
        self.scopes
            .iter()
            .rev()
            .find_map(|scope| scope.get(name))
            .copied()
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
        self.targets.names.insert(ptr::from_ref(name), target);
    }

    fn resolve(
        &mut self,
        expr: &'a syntax::Expr,
        references: &mut Vec<ValueReference>,
    ) -> Result<(), ResolveError> {
        match expr {
            syntax::Expr::Name(reference) => {
                let name = &reference.name;
                let target = if let Some(target) = self.local_value(name.as_str()) {
                    ValueTarget::Binding(target)
                } else if let Some(scope) = self.module {
                    if let Some(error) = scope.value_errors.get(name.as_str()) {
                        return Err(error.clone());
                    }
                    match scope.values.get(name.as_str()) {
                        Some(target) => *target,
                        None => {
                            return Err(scope
                                .module_errors
                                .get(name.as_str())
                                .cloned()
                                .unwrap_or_else(|| unknown_value(name)));
                        }
                    }
                } else {
                    return Err(unknown_value(name));
                };
                self.reference(name, target, references);
            }
            syntax::Expr::Member { base, .. } => self.resolve(base, references)?,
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
                if let Some(scope) = self.module {
                    let resolved = resolve_tag(scope, tag)?;
                    for &(_, argument) in &resolved.arguments {
                        match argument {
                            CallArgument::Expr(expr) => self.resolve(expr, references)?,
                            CallArgument::Array(items) => {
                                for item in items {
                                    self.resolve(item, references)?;
                                }
                            }
                        }
                    }
                    self.targets.tags.insert(ptr::from_ref(tag), resolved);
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

fn default_attributes(
    parameter: &syntax::Attributed<syntax::Parameter>,
) -> impl Iterator<Item = &syntax::Attribute> {
    parameter
        .attributes
        .iter()
        .filter(|attribute| attribute.name.as_str() == "default")
}

fn resolve_tag<'a>(
    scope: &ModuleScope<'a>,
    tag: &'a syntax::Tag,
) -> Result<ResolvedTag<'a>, ResolveError> {
    let (name, qualifiers) = tag.name.as_slice().split_last().expect("a tag has a name");
    if let Some(qualifier) = qualifiers.first() {
        return Err(scope
            .module_errors
            .get(qualifier.as_str())
            .cloned()
            .unwrap_or(ResolveError::ModuleReference {
                cursor: qualifier.cursor,
            }));
    }
    if let Some(error) = scope.value_errors.get(name.as_str()) {
        return Err(error.clone());
    }
    let invalid = |message, cursor| ResolveError::InvalidTag { message, cursor };
    let Some(&target) = scope.values.get(name.as_str()) else {
        return Err(unknown_value(name));
    };
    let ValueTarget::Constructor(owner, type_parameters) = target else {
        return Err(invalid(
            format!("{:?} is not a tag constructor", name.as_str()),
            name.cursor,
        ));
    };
    let Some(constructor) = scope.tagged_constructors.get(&owner) else {
        return Err(invalid(
            format!("{:?} has no @tag attribute", name.as_str()),
            name.cursor,
        ));
    };
    let constructor = constructor.as_ref().map_err(Clone::clone)?;
    let parameters = constructor.parameters;
    let mut arguments = vec![None; parameters.len()];
    let children = tag.children.as_deref().unwrap_or_default();
    if let Some((index, shape)) = constructor.children {
        arguments[index] = match (shape, children) {
            (ChildShape::Array, _) => Some(CallArgument::Array(children)),
            (ChildShape::Single, [child]) => Some(CallArgument::Expr(child)),
            (ChildShape::Single, []) if default_attributes(&parameters[index]).next().is_some() => {
                None
            }
            (ChildShape::Single, _) => {
                return Err(invalid(
                    format!(
                        "tag {:?} expects one child, found {}",
                        name.as_str(),
                        children.len()
                    ),
                    name.cursor,
                ));
            }
        };
    } else if !children.is_empty() {
        return Err(invalid(
            format!("tag {:?} does not accept children", name.as_str()),
            name.cursor,
        ));
    }
    for argument in &tag.arguments {
        let label = argument.name.as_str();
        let Some(index) = constructor
            .labels
            .iter()
            .position(|&name| name == Some(label))
        else {
            return Err(invalid(
                format!("unknown tag argument {label:?}"),
                argument.name.cursor,
            ));
        };
        if arguments[index]
            .replace(CallArgument::Expr(&argument.value))
            .is_some()
        {
            return Err(invalid(
                format!("duplicate tag argument {label:?}"),
                argument.name.cursor,
            ));
        }
    }
    for ((argument, parameter), label) in arguments.iter().zip(parameters).zip(&constructor.labels)
    {
        if let Some(label) = label
            && argument.is_none()
            && default_attributes(parameter).next().is_none()
        {
            return Err(invalid(
                format!("missing tag argument {label:?}"),
                name.cursor,
            ));
        }
    }
    Ok(ResolvedTag {
        owner,
        name,
        type_parameters,
        parameters,
        arguments: arguments
            .into_iter()
            .enumerate()
            .filter_map(|(index, argument)| argument.map(|argument| (index, argument)))
            .collect(),
    })
}

fn unknown_value(name: &syntax::Identifier) -> ResolveError {
    ResolveError::UnknownValue {
        name: name.as_str().into(),
        cursor: name.cursor,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Cursor, parse_from_str};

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
