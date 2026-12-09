use super::{ResolveError, ValueTarget};
use crate::semantics::{TypeDeclaration, TypeId, ValueId};
use crate::syntax;
use std::collections::HashMap;

pub(super) struct TaggedConstructor<'a> {
    pub(super) parameters: &'a [syntax::Attributed<syntax::Parameter>],
    pub(super) labels: Vec<Option<&'a str>>,
    pub(super) children: Option<(usize, ChildShape)>,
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

impl<'a> TaggedConstructor<'a> {
    fn new(parameters: &'a [syntax::Attributed<syntax::Parameter>]) -> Result<Self, ResolveError> {
        let mut seen = HashMap::new();
        let mut labels = Vec::with_capacity(parameters.len());
        let mut children = None;
        for (index, parameter) in parameters.iter().enumerate() {
            let mut children_attributes = parameter
                .attributes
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
                if let Some(rename) = parameter
                    .attributes
                    .iter()
                    .find(|attr| attr.name.as_str() == "attr")
                {
                    return Err(ResolveError::InvalidTag {
                        message: "@attr cannot name a @children parameter".into(),
                        cursor: rename.name.cursor,
                    });
                }
                let Some(ty) = &parameter.item.ty else {
                    return Err(ResolveError::InvalidTag {
                        message: "@children requires a type annotation".into(),
                        cursor: attr.name.cursor,
                    });
                };
                children = Some((index, ChildShape::declared(ty)));
                labels.push(None);
                continue;
            }
            let mut attributes = parameter
                .attributes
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
                &parameter.item.name
            };
            let parameter_name = parameter.item.name.as_str();
            if seen
                .insert(label.as_str(), parameter_name)
                .is_some_and(|previous| previous != parameter_name)
            {
                return Err(ResolveError::InvalidTag {
                    message: format!("duplicate tag parameter name {:?}", label.as_str()),
                    cursor: label.cursor,
                });
            }
            labels.push(Some(label.as_str()));
        }
        Ok(Self {
            parameters,
            labels,
            children,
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
    pub(super) tagged_constructors: HashMap<TypeId, Result<TaggedConstructor<'a>, ResolveError>>,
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
        let (name, constructor) = match &item.item {
            syntax::ModuleItem::TypeDefinition {
                name, constructor, ..
            } => (name, Some(constructor.as_slice())),
            syntax::ModuleItem::TypeDeclaration {
                name, constructor, ..
            } => (
                name,
                constructor
                    .as_ref()
                    .filter(|types| types.is_empty())
                    .map(|_| &[][..]),
            ),
            _ => return,
        };
        if self.type_errors.contains_key(name.as_str()) {
            return;
        }
        let owner = self.types[name.as_str()];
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
        } else if let Some(parameters) = constructor {
            TaggedConstructor::new(parameters)
        } else {
            Err(ResolveError::InvalidTag {
                message: "@tag requires a constructor with named parameters or no parameters"
                    .into(),
                cursor: attr.name.cursor,
            })
        };
        if let Err(error) = &result {
            errors.push(error.clone());
        }
        self.tagged_constructors.insert(owner, result);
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
                    declarations.push(TypeDeclaration {
                        name: name.as_str().into(),
                        parameter_count: parameters.as_deref().unwrap_or_default().len(),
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
