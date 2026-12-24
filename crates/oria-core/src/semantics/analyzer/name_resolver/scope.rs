mod aliases;

use super::{ResolveError, ValueTarget};
use crate::semantics::{
    ContractId, ExportedValue, Exports, LiteralScope, TypeDeclaration, TypeId, ValueId,
};
use crate::syntax;
use std::collections::{HashMap, HashSet};
use std::{rc::Rc, sync::Arc};

#[derive(Clone)]
pub(super) struct TaggedCallable<'a> {
    pub(super) parameters: Vec<TagParameter<'a>>,
    pub(super) children: Option<(usize, ChildShape)>,
    pub(super) lambda: Option<&'a syntax::Lambda>,
}

#[derive(Clone)]
pub(super) struct TagParameter<'a> {
    pub(super) name: Option<&'a syntax::Identifier>,
    pub(super) label: Option<&'a str>,
    pub(super) default: Option<&'a syntax::Expr>,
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
            let mut defaults = attributes
                .iter()
                .filter(|attr| attr.name.as_str() == "default");
            let default = defaults.next().map(|attr| match &attr.argument {
                Some(syntax::AttributeArg::Expr(expr)) => Ok(expr.as_ref()),
                _ => Err(ResolveError::InvalidDefault { message: "@default requires an expression written as @default(= expression)", cursor: attr.name.cursor }),
            }).transpose()?;
            if let Some(attr) = defaults.next() {
                return Err(ResolveError::InvalidDefault {
                    message: "duplicate @default attribute",
                    cursor: attr.name.cursor,
                });
            }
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
                    name: name.or(Some(&attr.name)),
                    label: None,
                    default,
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
                    message: "an unnamed tag parameter requires @attr(name) or @children".into(),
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
                name: name.or(Some(label)),
                label: Some(label.as_str()),
                default,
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
    literal_scope: std::cell::OnceCell<LiteralScope>,
    pub(in crate::semantics::analyzer) type_parameters:
        HashMap<TypeId, &'a [syntax::TypeParameter]>,
    pub(super) contracts: HashMap<&'a str, ContractId>,
    pub(super) types: HashMap<&'a str, TypeId>,
    pub(super) values: HashMap<&'a str, ValueTarget<'a>>,
    pub(super) type_errors: HashMap<&'a str, ResolveError>,
    pub(super) value_errors: HashMap<&'a str, ResolveError>,
    pub(super) module_errors: HashMap<&'a str, ResolveError>,
    pub(super) tags: HashMap<&'a str, Result<TaggedCallable<'a>, ResolveError>>,
    pub(super) modules: HashMap<&'a str, Rc<ModuleScope<'a>>>,
    pub(in crate::semantics::analyzer) alias_uses: std::cell::RefCell<Vec<super::AliasUse>>,
    aliases: HashSet<&'a str>,
    pub(in crate::semantics::analyzer) alias_applications:
        HashMap<&'a str, Arc<super::AliasApplication<'a>>>,
    pub(in crate::semantics::analyzer) specializations: Vec<&'a syntax::Identifier>,
    exported_types: HashSet<&'a str>,
    exported_values: HashSet<&'a str>,
    exported_modules: HashSet<&'a str>,
    exported_contracts: HashSet<&'a str>,
}

impl<'a> ModuleScope<'a> {
    pub(super) fn literal_scope(&self) -> &LiteralScope {
        self.literal_scope.get_or_init(|| {
            let mut scope = LiteralScope::default();
            for (&name, target) in &self.values {
                if let ValueTarget::Binding(id) = target {
                    scope.bindings_mut().insert(name.into(), *id);
                }
            }
            scope
        })
    }

    pub(super) fn record_alias_use<'p>(
        &self,
        alias: &super::AliasApplication<'_>,
        inputs: Vec<crate::semantics::Type>,
        parameters: impl Iterator<Item = &'p syntax::TypeParameter>,
        cursor: Option<crate::Cursor>,
    ) {
        if inputs.is_empty() {
            return;
        }
        let usage = super::AliasUse {
            definition: std::ptr::from_ref(alias.name),
            inputs,
            parameters: parameters.cloned().collect(),
            cursor,
        };
        let mut uses = self.alias_uses.borrow_mut();
        if !uses.contains(&usage) {
            uses.push(usage);
        }
    }

    pub(in crate::semantics::analyzer) fn visit_scopes(&self, visit: &mut impl FnMut(&Self)) {
        visit(self);
        for (name, module) in &self.modules {
            if !self.aliases.contains(name) {
                module.visit_scopes(visit);
            }
        }
    }

    pub(in crate::semantics::analyzer) fn exports(
        &self,
        bounds: &HashMap<*const syntax::Identifier, Vec<crate::semantics::ContractBound>>,
    ) -> Exports {
        self.collect_exports(&mut HashMap::new(), bounds)
    }

    fn collect_exports(
        &self,
        modules: &mut HashMap<*const Self, Arc<Exports>>,
        bounds: &HashMap<*const syntax::Identifier, Vec<crate::semantics::ContractBound>>,
    ) -> Exports {
        Exports {
            aliases: self
                .alias_applications
                .iter()
                .filter(|(name, _)| {
                    self.exported_types.contains(*name)
                        || self.exported_values.contains(*name)
                        || self.exported_contracts.contains(*name)
                })
                .map(|(&name, args)| {
                    (
                        name.into(),
                        crate::semantics::ExportedAlias {
                            parameter_count: args.parameters.len(),
                            arguments: args.arguments.clone(),
                            bounds: bounds[&std::ptr::from_ref(args.name)].clone(),
                        },
                    )
                })
                .collect(),
            contracts: self
                .exported_contracts
                .iter()
                .map(|&name| (name.into(), self.contracts[name]))
                .collect(),
            types: self
                .exported_types
                .iter()
                .map(|&name| (name.into(), self.types[name]))
                .collect(),
            values: self
                .exported_values
                .iter()
                .map(|&name| {
                    let value = match self.values[name] {
                        ValueTarget::Binding(id) => ExportedValue::Binding(id),
                        ValueTarget::Constructor(id, _) => ExportedValue::Constructor(id),
                        ValueTarget::Contract(_) => unreachable!("contracts have separate exports"),
                    };
                    (name.into(), value)
                })
                .collect(),
            modules: self
                .exported_modules
                .iter()
                .map(|&name| {
                    let module = &self.modules[name];
                    let key = Rc::as_ptr(module);
                    let exports = if let Some(exports) = modules.get(&key) {
                        Arc::clone(exports)
                    } else {
                        let exports = Arc::new(module.collect_exports(modules, bounds));
                        modules.insert(key, Arc::clone(&exports));
                        exports
                    };
                    (name.into(), exports)
                })
                .collect(),
        }
    }

    pub(super) fn collect_names(
        module: &'a syntax::Module,
        declarations: &mut Vec<TypeDeclaration>,
        next_id: &mut usize,
        next_contract: &mut usize,
        errors: &mut Vec<ResolveError>,
    ) -> Self {
        let mut scope = Self::collect_type_names(module, declarations, errors);
        scope.register_values(module, next_id, errors);
        for item in &module.items {
            let name = match &item.item {
                syntax::ModuleItem::Binding { name, .. }
                | syntax::ModuleItem::TypeDeclaration { name, .. }
                | syntax::ModuleItem::TypeDefinition { name, .. }
                | syntax::ModuleItem::Contract { name, .. }
                | syntax::ModuleItem::Module { name, .. } => name,
                _ => continue,
            };
            if matches!(item.item, syntax::ModuleItem::Contract { .. }) {
                let std::collections::hash_map::Entry::Vacant(entry) =
                    scope.contracts.entry(name.as_str())
                else {
                    errors.push(ResolveError::DuplicateContract {
                        name: name.as_str().into(),
                        cursor: name.cursor,
                    });
                    continue;
                };
                entry.insert(ContractId(*next_contract));
                *next_contract += 1;
            }
            let mut attributes = item
                .attributes
                .iter()
                .filter(|attr| attr.name.as_str() == "export");
            if let Some(attr) = attributes.next() {
                if attr.argument.is_some() {
                    errors.push(ResolveError::InvalidExport {
                        message: "@export does not take an argument",
                        cursor: attr.name.cursor,
                    });
                }
                if let Some(duplicate) = attributes.next() {
                    errors.push(ResolveError::InvalidExport {
                        message: "duplicate @export attribute",
                        cursor: duplicate.name.cursor,
                    });
                }
                match &item.item {
                    syntax::ModuleItem::Binding { .. } => {
                        scope.exported_values.insert(name.as_str());
                    }
                    syntax::ModuleItem::Module { .. } => {
                        scope.exported_modules.insert(name.as_str());
                    }
                    syntax::ModuleItem::Contract { .. } => {
                        scope.exported_contracts.insert(name.as_str());
                    }
                    syntax::ModuleItem::TypeDefinition { .. }
                    | syntax::ModuleItem::TypeDeclaration {
                        constructor: Some(_),
                        ..
                    } => {
                        scope.exported_types.insert(name.as_str());
                        scope.exported_values.insert(name.as_str());
                    }
                    syntax::ModuleItem::TypeDeclaration {
                        constructor: None, ..
                    } => {
                        scope.exported_types.insert(name.as_str());
                    }
                    _ => unreachable!("only module, value and type names are collected here"),
                }
            }
            if let syntax::ModuleItem::Module { body, .. } = &item.item {
                if scope.modules.contains_key(name.as_str())
                    || scope.values.contains_key(name.as_str())
                    || scope.module_errors.contains_key(name.as_str())
                {
                    errors.push(ResolveError::DuplicateValue {
                        name: name.as_str().into(),
                        cursor: name.cursor,
                    });
                    continue;
                }
                let child = Self::collect_names(body, declarations, next_id, next_contract, errors);
                scope.modules.insert(name.as_str(), Rc::new(child));
            }
        }
        scope.resolve_aliases(module, declarations, errors);
        scope
    }

    pub(in crate::semantics::analyzer) fn descendant(&self, path: &[&str]) -> &Self {
        path.iter().fold(self, |scope, &name| {
            scope
                .modules
                .get(name)
                .expect("the module path was collected")
        })
    }

    pub(super) fn contract_id(
        &self,
        reference: &syntax::ContractRef,
    ) -> Result<ContractId, ResolveError> {
        let (name, path) = reference
            .name
            .as_slice()
            .split_last()
            .expect("a contract reference has a name");
        let scope = self.module_path(path)?;
        let id = scope.contracts.get(name.as_str()).copied().ok_or_else(|| {
            ResolveError::UnknownContract {
                name: name.as_str().into(),
                cursor: name.cursor,
            }
        })?;
        if !path.is_empty() {
            require_export(&scope.exported_contracts, name)?;
        }
        Ok(id)
    }

    pub(in crate::semantics::analyzer) fn definition_scopes(
        &self,
        types: usize,
        values: usize,
    ) -> (Vec<&Self>, Vec<&Self>) {
        let mut type_scopes = vec![self; types];
        let mut value_scopes = vec![self; values];
        self.assign_definition_scopes(&mut type_scopes, &mut value_scopes);
        (type_scopes, value_scopes)
    }

    fn assign_definition_scopes<'s>(
        &'s self,
        type_scopes: &mut [&'s Self],
        value_scopes: &mut [&'s Self],
    ) {
        for (name, id) in &self.types {
            if self.aliases.contains(name) {
                continue;
            }
            type_scopes[id.0] = self;
        }
        for (name, target) in &self.values {
            if self.aliases.contains(name) {
                continue;
            }
            if let ValueTarget::Binding(id) = target {
                value_scopes[id.0] = self;
            }
        }
        for (name, module) in &self.modules {
            if self.aliases.contains(name) {
                continue;
            }
            module.assign_definition_scopes(type_scopes, value_scopes);
        }
    }

    pub(super) fn module_path(&self, path: &[syntax::Identifier]) -> Result<&Self, ResolveError> {
        let mut scope = self;
        for (index, name) in path.iter().enumerate() {
            if let Some(error) = scope.module_errors.get(name.as_str()) {
                return Err(error.clone());
            }
            let child = scope
                .modules
                .get(name.as_str())
                .ok_or(ResolveError::ModuleReference {
                    cursor: name.cursor,
                })?;
            if index != 0 {
                scope.require_module_export(name)?;
            }
            scope = child;
        }
        Ok(scope)
    }

    pub(super) fn require_module_export(
        &self,
        name: &syntax::Identifier,
    ) -> Result<(), ResolveError> {
        require_export(&self.exported_modules, name)
    }

    pub(super) fn require_value_export(
        &self,
        name: &syntax::Identifier,
    ) -> Result<(), ResolveError> {
        require_export(&self.exported_values, name)
    }

    pub(super) fn value_target(
        &self,
        name: &syntax::Identifier,
        qualified: bool,
    ) -> Result<Option<ValueTarget<'a>>, ResolveError> {
        if let Some(&target) = self.values.get(name.as_str()) {
            if qualified {
                self.require_value_export(name)?;
            }
            return Ok(Some(target));
        }
        if let Some(&contract) = self.contracts.get(name.as_str()) {
            if qualified {
                require_export(&self.exported_contracts, name)?;
            }
            return Ok(Some(ValueTarget::Contract(contract)));
        }
        Ok(None)
    }

    pub(super) fn require_type_export(
        &self,
        name: &syntax::Identifier,
    ) -> Result<(), ResolveError> {
        require_export(&self.exported_types, name)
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

    pub(in crate::semantics::analyzer) fn tagged_lambda(
        &self,
        name: &str,
    ) -> Option<&'a syntax::Lambda> {
        self.tags.get(name)?.as_ref().ok()?.lambda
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
                } => TaggedCallable::anonymous(parameters),
                syntax::ModuleItem::Binding { body, .. } => tagged_function(body, name),
                _ => Err(ResolveError::InvalidTag {
                    message: "@tag requires a constructor".into(),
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
            match &item.item {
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
                    let id = TypeId(declarations.len());
                    entry.insert(id);
                    scope
                        .type_parameters
                        .insert(id, parameters.as_deref().unwrap_or_default());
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
                        bounds: vec![],
                        has_literal_parser: parser.is_some(),
                    });
                    continue;
                }
                syntax::ModuleItem::Module { .. } => continue,
                syntax::ModuleItem::ExternalModule { name } => {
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
                syntax::ModuleItem::Contract { .. } | syntax::ModuleItem::Impl { .. } => continue,
                syntax::ModuleItem::Alias { .. } => continue,
                syntax::ModuleItem::Binding { .. } => continue,
            };
        }
        scope
    }
}

fn require_export(exports: &HashSet<&str>, name: &syntax::Identifier) -> Result<(), ResolveError> {
    if exports.contains(name.as_str()) {
        Ok(())
    } else {
        Err(ResolveError::PrivateName {
            name: name.as_str().into(),
            cursor: name.cursor,
        })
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
    result.map_err(|error| match error {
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
