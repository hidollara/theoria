use super::{ModuleScope, ResolveError};
use crate::semantics::{Type, TypeDeclaration};
use crate::syntax::{self, Attributed, ModuleItem};
use std::collections::{HashMap, HashSet};

impl<'a> ModuleScope<'a> {
    pub(in crate::semantics::analyzer) fn visit_specializations(
        &self,
        visit: &mut impl FnMut(
            &syntax::Identifier,
            &[Type],
            Option<crate::semantics::TypeId>,
            Option<super::ValueTarget<'a>>,
            Option<crate::semantics::ContractId>,
        ),
    ) {
        for name in &self.specializations {
            let key = name.as_str();
            visit(
                name,
                &self.fixed_arguments[key],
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
        if parameters
            .as_ref()
            .is_some_and(|parameters| !parameters.is_empty())
        {
            return Err(ResolveError::Unsupported {
                construct: "aliases with their own type parameters",
                cursor: alias.cursor,
            });
        }
        let path = target.as_slice();
        resolving.insert(key);
        let dependency = self
            .resolve_alias(&path[0], pending, resolving, declarations)
            .and_then(|()| {
                let mut names = Vec::new();
                for arg in type_arguments.iter().flatten() {
                    argument_names(arg, &mut names);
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
        let inherited = source.fixed_arguments.get(name).cloned();
        let fixed = if let Some(args) = type_arguments {
            if module.is_some() || inherited.is_some() {
                return Err(ResolveError::InvalidAlias {
                    message: "this alias target does not accept type arguments".into(),
                    cursor: last.cursor,
                });
            }
            let args = args
                .iter()
                .map(|arg| match arg {
                    syntax::TypeArgument::Type(ty) => {
                        super::super::resolve_type(ty, &[], self, declarations)
                    }
                    syntax::TypeArgument::Bottom => Ok(Type::Union(vec![])),
                    syntax::TypeArgument::Infer(cursor) => {
                        Err(ResolveError::UnresolvedTypeArgument { cursor: *cursor })
                    }
                })
                .collect::<Result<Vec<_>, _>>()?;
            Some(args.into())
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
        if let Some(fixed) = fixed {
            self.fixed_arguments.insert(key, fixed);
            if type_arguments.is_some() {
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

fn argument_names<'a>(arg: &'a syntax::TypeArgument, names: &mut Vec<&'a syntax::Identifier>) {
    if let syntax::TypeArgument::Type(ty) = arg {
        type_names(ty, names);
    }
}

fn type_names<'a>(ty: &'a syntax::Type, names: &mut Vec<&'a syntax::Identifier>) {
    match ty {
        syntax::Type::Named(ty) => {
            names.push(&ty.name.as_slice()[0]);
            for arg in ty.arguments.iter().flatten() {
                argument_names(arg, names);
            }
        }
        syntax::Type::Array(ty) | syntax::Type::Group(ty) => type_names(ty, names),
        syntax::Type::Union(types) => {
            for ty in types {
                type_names(ty, names);
            }
        }
        syntax::Type::Function { parameters, result } => {
            for parameter in parameters {
                type_names(&parameter.item, names);
            }
            type_names(result, names);
        }
    }
}
