use super::{ResolveError, ValueTarget};
use crate::semantics::{TypeDeclaration, TypeId, ValueId};
use crate::syntax;
use std::collections::HashMap;

#[derive(Default)]
pub(in crate::semantics::analyzer) struct ModuleScope<'a> {
    pub(super) types: HashMap<&'a str, TypeId>,
    pub(super) values: HashMap<&'a str, ValueTarget<'a>>,
    pub(super) type_errors: HashMap<&'a str, ResolveError>,
    pub(super) value_errors: HashMap<&'a str, ResolveError>,
    pub(super) module_errors: HashMap<&'a str, ResolveError>,
    pub(super) tagged_constructors: HashMap<TypeId, &'a [syntax::Attributed<syntax::Parameter>]>,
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
        for attr in item
            .attributes
            .iter()
            .filter(|attr| attr.name.as_str() == "tag")
        {
            let message = if attr.argument.is_some() {
                "@tag does not take an argument"
            } else if let Some(constructor) = constructor {
                if let std::collections::hash_map::Entry::Vacant(entry) =
                    self.tagged_constructors.entry(owner)
                {
                    entry.insert(constructor);
                    continue;
                }
                "duplicate @tag attribute"
            } else {
                "@tag requires a constructor with named parameters or no parameters"
            };
            errors.push(ResolveError::InvalidTag {
                message: message.into(),
                cursor: attr.name.cursor,
            });
        }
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
