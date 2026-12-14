use super::{ModuleScope, ResolveError};
use crate::syntax::{self, Attributed, ModuleItem};
use std::collections::{HashMap, HashSet};

impl<'a> ModuleScope<'a> {
    pub(super) fn resolve_aliases(
        &mut self,
        module: &'a syntax::Module,
        errors: &mut Vec<ResolveError>,
    ) {
        let mut pending = HashMap::new();
        for item in &module.items {
            let ModuleItem::Alias { name, .. } = &item.item else {
                continue;
            };
            let key = name.as_str();
            if self.types.contains_key(key)
                || self.values.contains_key(key)
                || self.contracts.contains_key(key)
                || self.modules.contains_key(key)
                || self.module_errors.contains_key(key)
                || pending.contains_key(key)
            {
                errors.push(ResolveError::InvalidAlias {
                    message: format!("name {key:?} is already declared").into(),
                    cursor: name.cursor,
                });
            } else {
                pending.insert(key, item);
            }
        }
        let mut resolving = HashSet::new();
        for item in &module.items {
            if let ModuleItem::Alias { name, .. } = &item.item
                && let Err(error) = self.resolve_alias(name, &mut pending, &mut resolving)
                && !errors.contains(&error)
            {
                errors.push(error);
            }
        }
    }

    fn resolve_alias(
        &mut self,
        alias: &'a syntax::Identifier,
        pending: &mut HashMap<&'a str, &'a Attributed<ModuleItem>>,
        resolving: &mut HashSet<&'a str>,
    ) -> Result<(), ResolveError> {
        let key = alias.as_str();
        if resolving.contains(key) {
            return Err(ResolveError::InvalidAlias {
                message: format!("cyclic alias {key:?}").into(),
                cursor: alias.cursor,
            });
        }
        let Some(item) = pending.remove(key) else {
            return Ok(());
        };
        let ModuleItem::Alias {
            parameters,
            target,
            type_arguments,
            ..
        } = &item.item
        else {
            unreachable!()
        };
        if parameters.is_some() || type_arguments.is_some() {
            return Err(ResolveError::Unsupported {
                construct: "specialized aliases",
                cursor: alias.cursor,
            });
        }
        let path = target.as_slice();
        resolving.insert(key);
        let dependency = self.resolve_alias(&path[0], pending, resolving);
        resolving.remove(key);
        dependency?;
        let (last, qualifiers) = path.split_last().unwrap();
        let source = self.module_path(qualifiers)?;
        let name = last.as_str();
        let qualified = !qualifiers.is_empty();
        let ty = source
            .types
            .get(name)
            .copied()
            .filter(|_| !qualified || source.exported_types.contains(name));
        let value = source
            .values
            .get(name)
            .copied()
            .filter(|_| !qualified || source.exported_values.contains(name));
        let contract = source
            .contracts
            .get(name)
            .copied()
            .filter(|_| !qualified || source.exported_contracts.contains(name));
        let module = source
            .modules
            .get(name)
            .filter(|_| !qualified || source.exported_modules.contains(name))
            .cloned();
        let tag = value.and_then(|_| source.tags.get(name)).cloned();
        if ty.is_none() && value.is_none() && contract.is_none() && module.is_none() {
            if source.types.contains_key(name)
                || source.values.contains_key(name)
                || source.contracts.contains_key(name)
                || source.modules.contains_key(name)
            {
                return Err(ResolveError::PrivateName {
                    name: name.into(),
                    cursor: last.cursor,
                });
            }
            return Err(ResolveError::InvalidAlias {
                message: format!("unknown alias target {name:?}").into(),
                cursor: last.cursor,
            });
        }
        let mut exports = item
            .attributes
            .iter()
            .filter(|attr| attr.name.as_str() == "export");
        let export = exports.next();
        if let Some(attr) = export
            && attr.argument.is_some()
        {
            return Err(ResolveError::InvalidExport {
                message: "@export does not take an argument",
                cursor: attr.name.cursor,
            });
        }
        if let Some(attr) = exports.next() {
            return Err(ResolveError::InvalidExport {
                message: "duplicate @export attribute",
                cursor: attr.name.cursor,
            });
        }
        self.aliases.insert(key);
        if let Some(id) = ty {
            self.types.insert(key, id);
            if export.is_some() {
                self.exported_types.insert(key);
            }
        }
        if let Some(value) = value {
            self.values.insert(key, value);
            if export.is_some() {
                self.exported_values.insert(key);
            }
        }
        if let Some(tag) = tag {
            self.tags.insert(key, tag);
        }
        if let Some(id) = contract {
            self.contracts.insert(key, id);
            if export.is_some() {
                self.exported_contracts.insert(key);
            }
        }
        if let Some(module) = module {
            self.modules.insert(key, module);
            if export.is_some() {
                self.exported_modules.insert(key);
            }
        }
        Ok(())
    }
}
