use super::{ModuleScope, ResolveError};
use crate::semantics::{Type, TypeDeclaration};
use crate::syntax::{self, Attributed, ModuleItem};
use std::collections::{HashMap, HashSet};

impl<'a> ModuleScope<'a> {
    pub(in crate::semantics::analyzer) fn visit_specializations(
        &self,
        visit: &mut impl FnMut(
            &syntax::Identifier,
            &super::super::AliasApplication<'a>,
            &ModuleScope<'a>,
            Option<crate::semantics::TypeId>,
            Option<super::ValueTarget<'a>>,
            Option<crate::semantics::ContractId>,
        ),
    ) {
        for name in &self.specializations {
            let key = name.as_str();
            visit(
                name,
                &self.alias_applications[key],
                self,
                self.types.get(key).copied(),
                self.values.get(key).copied(),
                self.contracts.get(key).copied(),
            );
        }
        for (name, module) in &self.modules {
            if !self.aliases.contains(name) {
                module.visit_specializations(visit);
            }
        }
    }

    pub(super) fn resolve_aliases(
        &mut self,
        module: &'a syntax::Module,
        declarations: &[TypeDeclaration],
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
                && let Err(error) =
                    self.resolve_alias(name, &mut pending, &mut resolving, declarations)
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
        declarations: &[TypeDeclaration],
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
        let parameters = parameters.as_deref().unwrap_or_default();
        let mut declared = HashSet::new();
        for parameter in parameters {
            if !declared.insert(parameter.name.as_str()) {
                return Err(ResolveError::InvalidAlias {
                    message: format!(
                        "duplicate alias type parameter {:?}",
                        parameter.name.as_str()
                    )
                    .into(),
                    cursor: parameter.name.cursor,
                });
            }
        }
        let path = target.as_slice();
        resolving.insert(key);
        let dependency = self
            .resolve_alias(&path[0], pending, resolving, declarations)
            .and_then(|()| {
                let mut names = Vec::new();
                for arg in type_arguments.iter().flatten() {
                    argument_names(arg, &mut names, &declared);
                }
                for name in names {
                    self.resolve_alias(name, pending, resolving, declarations)?;
                }
                Ok(())
            });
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
        let inherited = source.alias_applications.get(name).cloned();
        let specialized = type_arguments.is_some() || !parameters.is_empty();
        let application = if specialized {
            if module.is_some() {
                return Err(ResolveError::InvalidAlias {
                    message: "this alias target does not accept type arguments".into(),
                    cursor: last.cursor,
                });
            }
            let args = type_arguments
                .iter()
                .flatten()
                .map(|arg| match arg {
                    syntax::TypeArgument::Type(ty) => {
                        super::super::resolve_type(ty, parameters, self, declarations)
                    }
                    syntax::TypeArgument::Bottom => Ok(Type::Union(vec![])),
                    syntax::TypeArgument::Infer(cursor) => {
                        Err(ResolveError::UnresolvedTypeArgument { cursor: *cursor })
                    }
                })
                .collect::<Result<Vec<_>, _>>()?;
            let arguments = if let Some(parent) = inherited {
                let expanded = parent.expand(last, &args)?;
                self.record_alias_use(&parent, args, parameters.iter(), last.cursor);
                expanded
            } else {
                args
            };
            Some(std::sync::Arc::new(super::super::AliasApplication {
                name: alias,
                parameters,
                arguments,
            }))
        } else {
            inherited
        };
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
        if let Some(application) = application {
            self.alias_applications.insert(key, application);
            if specialized {
                self.specializations.push(alias);
            }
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

fn argument_names<'a>(
    arg: &'a syntax::TypeArgument,
    names: &mut Vec<&'a syntax::Identifier>,
    declared: &HashSet<&str>,
) {
    if let syntax::TypeArgument::Type(ty) = arg {
        type_names(ty, names, declared);
    }
}

fn type_names<'a>(
    ty: &'a syntax::Type,
    names: &mut Vec<&'a syntax::Identifier>,
    declared: &HashSet<&str>,
) {
    match ty {
        syntax::Type::Named(ty) => {
            if ty.name.as_slice().len() != 1 || !declared.contains(ty.name.as_slice()[0].as_str()) {
                names.push(&ty.name.as_slice()[0]);
            }
            for arg in ty.arguments.iter().flatten() {
                argument_names(arg, names, declared);
            }
        }
        syntax::Type::Array(ty) | syntax::Type::Group(ty) => type_names(ty, names, declared),
        syntax::Type::Union(types) => {
            for ty in types {
                type_names(ty, names, declared);
            }
        }
        syntax::Type::Function { parameters, result } => {
            for parameter in parameters {
                type_names(&parameter.item, names, declared);
            }
            type_names(result, names, declared);
        }
    }
}
