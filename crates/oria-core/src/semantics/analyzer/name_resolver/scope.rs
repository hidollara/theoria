use super::{ResolveError, ValueTarget};
use crate::semantics::{TypeDeclaration, TypeId, ValueId};
use crate::syntax;
use std::collections::HashMap;

pub(super) struct TaggedCallable<'a> {
    pub(super) parameters: Vec<TagParameter<'a>>,
    pub(super) children: Option<(usize, ChildShape)>,
    pub(super) lambda: Option<&'a syntax::Lambda>,
}

pub(super) struct TagParameter<'a> {
    pub(super) name: Option<&'a syntax::Identifier>,
    pub(super) label: Option<&'a str>,
    pub(super) has_default: bool,
}

#[derive(Clone, Copy)]
pub(super) enum ChildShape {
    Single,
    Array,
}

impl ChildShape {
    fn declared(mut ty: &syntax::Type) -> Self {
        while let syntax::Type::Group(inner) = ty {
            ty = inner;
        }
        match ty {
            syntax::Type::Array(_) => Self::Array,
            _ => Self::Single,
        }
    }
}

impl<'a> TaggedCallable<'a> {
    fn named(
        parameters: &'a [syntax::Attributed<syntax::Parameter>],
    ) -> Result<Self, ResolveError> {
        Self::new(parameters.iter().map(|parameter| {
            (
                Some(&parameter.item.name),
                parameter.item.ty.as_ref(),
                parameter.attributes.as_slice(),
            )
        }))
    }

    fn anonymous(parameters: &'a [syntax::Attributed<syntax::Type>]) -> Result<Self, ResolveError> {
        Self::new(
            parameters
                .iter()
                .map(|parameter| (None, Some(&parameter.item), parameter.attributes.as_slice())),
        )
    }

    fn new(
        parameters: impl Iterator<
            Item = (
                Option<&'a syntax::Identifier>,
                Option<&'a syntax::Type>,
                &'a [syntax::Attribute],
            ),
        >,
    ) -> Result<Self, ResolveError> {
        let mut seen = HashMap::new();
        let mut slots = Vec::new();
        let mut children = None;
        for (index, (name, ty, attributes)) in parameters.enumerate() {
            let has_default = attributes
                .iter()
                .any(|attr| attr.name.as_str() == "default");
            let mut children_attributes = attributes
                .iter()
                .filter(|attr| attr.name.as_str() == "children");
            if let Some(attr) = children_attributes.next() {
                if attr.argument.is_some() {
                    return Err(ResolveError::InvalidTag {
                        message: "@children does not take an argument".into(),
                        cursor: attr.name.cursor,
                    });
                }
                if let Some(duplicate) = children_attributes.next() {
                    return Err(ResolveError::InvalidTag {
                        message: "duplicate @children attribute".into(),
                        cursor: duplicate.name.cursor,
                    });
                }
                if children.is_some() {
                    return Err(ResolveError::InvalidTag {
                        message: "a tag can have only one child parameter".into(),
                        cursor: attr.name.cursor,
                    });
                }
                if let Some(rename) = attributes.iter().find(|attr| attr.name.as_str() == "attr") {
                    return Err(ResolveError::InvalidTag {
                        message: "@attr cannot name a @children parameter".into(),
                        cursor: rename.name.cursor,
                    });
                }
                let Some(ty) = ty else {
                    return Err(ResolveError::InvalidTag {
                        message: "@children requires a type annotation".into(),
                        cursor: attr.name.cursor,
                    });
                };
                children = Some((index, ChildShape::declared(ty)));
                slots.push(TagParameter {
                    name,
                    label: None,
                    has_default,
                });
                continue;
            }
            let mut attributes = attributes
                .iter()
                .filter(|attr| attr.name.as_str() == "attr");
            let label = if let Some(attr) = attributes.next() {
                if let Some(duplicate) = attributes.next() {
                    return Err(ResolveError::InvalidTag {
                        message: "duplicate @attr attribute".into(),
                        cursor: duplicate.name.cursor,
                    });
                }
                let Some(syntax::AttributeArg::Identifier(label)) = &attr.argument else {
                    return Err(ResolveError::InvalidTag {
                        message: "@attr requires a tag argument name written as @attr(name)".into(),
                        cursor: attr.name.cursor,
                    });
                };
                label
            } else {
                name.ok_or_else(|| ResolveError::InvalidTag {
                    message: "an unnamed tag function parameter requires @attr(name) or @children"
                        .into(),
                    cursor: None,
                })?
            };
            let parameter_name = name.map(syntax::Identifier::as_str);
            if seen
                .insert(label.as_str(), parameter_name)
                .is_some_and(|previous| parameter_name.is_none() || previous != parameter_name)
            {
                return Err(ResolveError::InvalidTag {
                    message: format!("duplicate tag parameter name {:?}", label.as_str()),
                    cursor: label.cursor,
                });
            }
            slots.push(TagParameter {
                name,
                label: Some(label.as_str()),
                has_default,
            });
        }
        Ok(Self {
            parameters: slots,
            children,
            lambda: None,
        })
    }
}

#[derive(Default)]
pub(in crate::semantics::analyzer) struct ModuleScope<'a> {
    pub(super) types: HashMap<&'a str, TypeId>,
    pub(super) values: HashMap<&'a str, ValueTarget<'a>>,
    pub(super) type_errors: HashMap<&'a str, ResolveError>,
    pub(super) value_errors: HashMap<&'a str, ResolveError>,
    pub(super) module_errors: HashMap<&'a str, ResolveError>,
    pub(super) tags: HashMap<&'a str, Result<TaggedCallable<'a>, ResolveError>>,
}

impl<'a> ModuleScope<'a> {
    pub(super) fn collect_names(
        module: &'a syntax::Module,
        declarations: &mut Vec<TypeDeclaration>,
        next_id: &mut usize,
        errors: &mut Vec<ResolveError>,
    ) -> Self {
        let mut scope = Self::collect_type_names(module, declarations, errors);
        scope.register_values(module, next_id, errors);
        scope
    }

    fn register_values(
        &mut self,
        module: &'a syntax::Module,
        next_id: &mut usize,
        errors: &mut Vec<ResolveError>,
    ) {
        for item in &module.items {
            self.register_tag(item, errors);
            let (name, target) = match &item.item {
                syntax::ModuleItem::Binding { name, .. } => {
                    let target = ValueTarget::Binding(ValueId(*next_id));
                    (name, target)
                }
                syntax::ModuleItem::TypeDeclaration {
                    name,
                    parameters,
                    constructor: Some(_),
                    ..
                }
                | syntax::ModuleItem::TypeDefinition {
                    name, parameters, ..
                } => {
                    if let Some(error) = self.type_errors.get(name.as_str()) {
                        self.value_errors
                            .entry(name.as_str())
                            .or_insert_with(|| error.clone());
                        continue;
                    }
                    (
                        name,
                        ValueTarget::Constructor(
                            self.types[name.as_str()],
                            parameters.as_deref().unwrap_or_default(),
                        ),
                    )
                }
                _ => continue,
            };
            let std::collections::hash_map::Entry::Vacant(entry) = self.values.entry(name.as_str())
            else {
                if let std::collections::hash_map::Entry::Vacant(entry) =
                    self.value_errors.entry(name.as_str())
                {
                    let error = ResolveError::DuplicateValue {
                        name: name.as_str().into(),
                        cursor: name.cursor,
                    };
                    entry.insert(error.clone());
                    errors.push(error);
                }
                continue;
            };
            if matches!(target, ValueTarget::Binding(_)) {
                *next_id += 1;
            }
            entry.insert(target);
        }
    }

    fn register_tag(
        &mut self,
        item: &'a syntax::Attributed<syntax::ModuleItem>,
        errors: &mut Vec<ResolveError>,
    ) {
        let name = match &item.item {
            syntax::ModuleItem::TypeDefinition { name, .. }
            | syntax::ModuleItem::TypeDeclaration { name, .. } => {
                if self.type_errors.contains_key(name.as_str()) {
                    return;
                }
                name
            }
            syntax::ModuleItem::Binding { name, .. } => name,
            _ => return,
        };
        let mut attributes = item
            .attributes
            .iter()
            .filter(|attr| attr.name.as_str() == "tag");
        let Some(attr) = attributes.next() else {
            return;
        };
        let result = if attr.argument.is_some() {
            Err(ResolveError::InvalidTag {
                message: "@tag does not take an argument".into(),
                cursor: attr.name.cursor,
            })
        } else if let Some(duplicate) = attributes.next() {
            Err(ResolveError::InvalidTag {
                message: "duplicate @tag attribute".into(),
                cursor: duplicate.name.cursor,
            })
        } else {
            match &item.item {
                syntax::ModuleItem::TypeDefinition { constructor, .. } => {
                    TaggedCallable::named(constructor)
                }
                syntax::ModuleItem::TypeDeclaration {
                    constructor: Some(parameters),
                    ..
                } if parameters.is_empty() => TaggedCallable::named(&[]),
                syntax::ModuleItem::Binding { body, .. } => tagged_function(body, name),
                _ => Err(ResolveError::InvalidTag {
                    message: "@tag requires a constructor with named parameters or no parameters"
                        .into(),
                    cursor: attr.name.cursor,
                }),
            }
        };
        if let Err(error) = &result {
            errors.push(error.clone());
        }
        self.tags.entry(name.as_str()).or_insert(result);
    }

    pub(super) fn collect_type_names(
        module: &'a syntax::Module,
        declarations: &mut Vec<TypeDeclaration>,
        errors: &mut Vec<ResolveError>,
    ) -> Self {
        let mut scope = Self::default();
        for item in &module.items {
            let (construct, cursor) = match &item.item {
                syntax::ModuleItem::TypeDeclaration {
                    name, parameters, ..
                }
                | syntax::ModuleItem::TypeDefinition {
                    name, parameters, ..
                } => {
                    let std::collections::hash_map::Entry::Vacant(entry) =
                        scope.types.entry(name.as_str())
                    else {
                        if let std::collections::hash_map::Entry::Vacant(entry) =
                            scope.type_errors.entry(name.as_str())
                        {
                            let error = ResolveError::DuplicateType {
                                name: name.as_str().into(),
                                cursor: name.cursor,
                            };
                            entry.insert(error.clone());
                            errors.push(error);
                        }
                        continue;
                    };
                    entry.insert(TypeId(declarations.len()));
                    let mut parsers = item
                        .attributes
                        .iter()
                        .filter(|attribute| attribute.name.as_str() == "parse");
                    let parser = parsers.next();
                    if let Some(attribute) = parser {
                        if attribute.argument.is_some() {
                            errors.push(ResolveError::InvalidParse {
                                message: "@parse does not take an argument",
                                cursor: attribute.name.cursor,
                            });
                        }
                        if let Some(duplicate) = parsers.next() {
                            errors.push(ResolveError::InvalidParse {
                                message: "duplicate @parse attribute",
                                cursor: duplicate.name.cursor,
                            });
                        }
                    }
                    declarations.push(TypeDeclaration {
                        name: name.as_str().into(),
                        parameter_count: parameters.as_deref().unwrap_or_default().len(),
                        has_literal_parser: parser.is_some(),
                    });
                    continue;
                }
                syntax::ModuleItem::Module { name, .. }
                | syntax::ModuleItem::ExternalModule { name } => {
                    let error = ResolveError::Unsupported {
                        construct: "module declarations",
                        cursor: name.cursor,
                    };
                    scope
                        .module_errors
                        .entry(name.as_str())
                        .or_insert_with(|| error.clone());
                    errors.push(error);
                    continue;
                }
                syntax::ModuleItem::Contract { name, .. } => ("contracts", name.cursor),
                syntax::ModuleItem::Impl { contract, .. } => (
                    "contract implementations",
                    contract
                        .name
                        .as_slice()
                        .first()
                        .and_then(|name| name.cursor),
                ),
                syntax::ModuleItem::Alias { name, .. } => ("aliases", name.cursor),
                syntax::ModuleItem::Binding { .. } => continue,
            };
            errors.push(ResolveError::Unsupported { construct, cursor });
        }
        scope
    }
}

fn tagged_function<'a>(
    body: &'a syntax::BindingBody,
    name: &syntax::Identifier,
) -> Result<TaggedCallable<'a>, ResolveError> {
    let result = match body {
        syntax::BindingBody::Declaration(ty) => {
            let mut ty = ty;
            while let syntax::Type::Group(inner) = ty {
                ty = inner;
            }
            match ty {
                syntax::Type::Function { parameters, .. } => {
                    Some(TaggedCallable::anonymous(parameters))
                }
                _ => None,
            }
        }
        syntax::BindingBody::Definition(expr) => {
            let mut expr = expr;
            loop {
                match expr {
                    syntax::Expr::Body(body) => expr = &body.result,
                    syntax::Expr::Ascribed { expr: inner, .. } => expr = inner,
                    syntax::Expr::Lambda(lambda) => {
                        break Some(TaggedCallable::named(&lambda.parameters).map(
                            |mut signature| {
                                signature.lambda = Some(lambda);
                                signature
                            },
                        ));
                    }
                    _ => break None,
                }
            }
        }
    };
    let result = result.ok_or_else(|| ResolveError::InvalidTag {
        message: "@tag requires a function type declaration or a lambda definition".into(),
        cursor: name.cursor,
    })?;
    result
        .and_then(|signature| {
            if signature.lambda.is_none()
                && signature
                    .parameters
                    .iter()
                    .any(|parameter| parameter.has_default)
            {
                return Err(ResolveError::Unsupported {
                    construct: "defaults on type-only tag function declarations",
                    cursor: name.cursor,
                });
            }
            Ok(signature)
        })
        .map_err(|error| match error {
            ResolveError::InvalidTag {
                message,
                cursor: None,
            } => ResolveError::InvalidTag {
                message,
                cursor: name.cursor,
            },
            error => error,
        })
}
