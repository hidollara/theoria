use super::contract::Contracts;
use super::{
    CheckWarning, ContractDeclaration, ContractId, ContractImplementation, Type, TypeDeclaration,
    TypeId, ValueId,
};
use crate::{Cursor, syntax};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

#[derive(Debug, PartialEq, Eq)]
pub struct Library {
    declarations: Vec<TypeDeclaration>,
    members: Vec<Option<CheckedMembers>>,
    pub bindings: Vec<Binding>,
    generated_bindings: Vec<(ValueId, Binding)>,
    exports: Exports,
    contracts: Contracts,
    pub warnings: Vec<CheckWarning>,
}

impl Library {
    pub(super) fn new(
        declarations: Vec<TypeDeclaration>,
        members: Vec<Option<CheckedMembers>>,
        bindings: Vec<Binding>,
        generated_bindings: Vec<(ValueId, Binding)>,
        exports: Exports,
        contracts: Contracts,
    ) -> Self {
        let mut warnings = Vec::new();
        let mut visited = HashSet::new();
        for binding in bindings
            .iter()
            .chain(generated_bindings.iter().map(|(_, binding)| binding))
        {
            if let BindingBody::Definition(expr) = &binding.body {
                expr.collect_warnings(&mut warnings, &mut visited);
            }
        }
        for members in members.iter().flatten() {
            if let Some(definition) = &members.definition {
                for binding in &definition.bindings {
                    binding.expr.collect_warnings(&mut warnings, &mut visited);
                }
            }
        }
        Self {
            declarations,
            members,
            bindings,
            generated_bindings,
            exports,
            contracts,
            warnings,
        }
    }

    pub fn binding(&self, id: ValueId) -> Option<&Binding> {
        self.bindings.get(id.0).or_else(|| {
            let index = self
                .generated_bindings
                .binary_search_by_key(&id.0, |(id, _)| id.0)
                .ok()?;
            Some(&self.generated_bindings[index].1)
        })
    }

    pub fn type_declaration(&self, id: TypeId) -> Option<&TypeDeclaration> {
        self.declarations.get(id.0)
    }

    pub fn exports(&self) -> &Exports {
        &self.exports
    }

    pub fn contract(&self, id: ContractId) -> Option<&ContractDeclaration> {
        self.contracts.declarations.get(id.0)
    }

    pub fn implementations(&self) -> &[ContractImplementation] {
        &self.contracts.implementations
    }

    pub fn contract_bounds(&self, binding: ValueId) -> &[super::ContractBound] {
        self.contracts
            .bounds
            .get(&binding)
            .map_or(&[], Vec::as_slice)
    }

    pub fn member_declaration(&self, id: MemberId) -> Option<&MemberDeclaration> {
        self.members
            .get(id.owner.0)?
            .as_ref()?
            .members
            .get(id.index)
    }

    pub fn type_definition(&self, id: TypeId) -> Option<&TypeDefinition> {
        self.members.get(id.0)?.as_ref()?.definition.as_ref()
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Exports {
    pub(crate) aliases: HashMap<Box<str>, ExportedAlias>,
    pub(crate) contracts: HashMap<Box<str>, ContractId>,
    pub(crate) types: HashMap<Box<str>, TypeId>,
    pub(crate) values: HashMap<Box<str>, ExportedValue>,
    pub(crate) modules: HashMap<Box<str>, Arc<Exports>>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct ExportedAlias {
    pub parameter_count: usize,
    pub bounds: Vec<super::ContractBound>,
    /// Arguments of the original declaration, expressed in terms of the alias parameters.
    pub arguments: Vec<Type>,
}

impl Exports {
    pub fn alias(&self, name: &str) -> Option<&ExportedAlias> {
        self.aliases.get(name)
    }

    /// Type arguments already applied to this exported name.
    pub fn fixed_type_arguments(&self, name: &str) -> Option<&[Type]> {
        self.alias(name)
            .filter(|alias| alias.parameter_count == 0)
            .map(|alias| alias.arguments.as_slice())
    }

    pub fn contract(&self, name: &str) -> Option<ContractId> {
        self.contracts.get(name).copied()
    }
    pub fn type_id(&self, name: &str) -> Option<TypeId> {
        self.types.get(name).copied()
    }

    pub fn value(&self, name: &str) -> Option<ExportedValue> {
        self.values.get(name).copied()
    }

    pub fn module(&self, name: &str) -> Option<&Self> {
        self.modules.get(name).map(AsRef::as_ref)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExportedValue {
    Binding(ValueId),
    Constructor(TypeId),
}

#[derive(Debug, PartialEq, Eq)]
pub struct Binding {
    pub name: Box<str>,
    pub body: BindingBody,
}

impl Binding {
    pub fn ty(&self) -> &Type {
        match &self.body {
            BindingBody::Declaration(ty) => ty,
            BindingBody::Definition(expr) => &expr.ty,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum BindingBody {
    Declaration(Type),
    Definition(TypedExpr),
}

#[derive(Debug, PartialEq, Eq)]
pub struct TypedExpr {
    pub ty: Type,
    pub kind: ExprKind,
}

impl TypedExpr {
    fn collect_warnings(&self, warnings: &mut Vec<CheckWarning>, visited: &mut HashSet<ValueId>) {
        let children = match &self.kind {
            ExprKind::Reference(_)
            | ExprKind::Constructor(_)
            | ExprKind::ParseLiteral { .. }
            | ExprKind::ContractFunction(_) => return,
            ExprKind::Member { base: inner, .. }
            | ExprKind::ContractCall {
                receiver: inner, ..
            }
            | ExprKind::WithContracts { target: inner, .. }
            | ExprKind::Ascribed(inner)
            | ExprKind::Specialized { target: inner, .. }
            | ExprKind::Lambda { body: inner, .. } => {
                inner.collect_warnings(warnings, visited);
                return;
            }
            ExprKind::Body { result, bindings } => {
                result.collect_warnings(warnings, visited);
                for binding in bindings.iter() {
                    if visited.insert(binding.id) {
                        binding.expr.collect_warnings(warnings, visited);
                    }
                }
                return;
            }
            ExprKind::Call {
                callee, arguments, ..
            } => {
                callee.collect_warnings(warnings, visited);
                arguments
            }
            ExprKind::Match {
                arguments,
                branches,
                unreachable_branches,
            } => {
                for argument in arguments {
                    argument.collect_warnings(warnings, visited);
                }
                warnings.extend(
                    unreachable_branches
                        .iter()
                        .map(|&cursor| CheckWarning::UnreachableBranch { cursor }),
                );
                branches
            }
            ExprKind::Array(items) => items,
        };
        for child in children {
            child.collect_warnings(warnings, visited);
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct LocalBinding {
    pub id: ValueId,
    pub expr: TypedExpr,
}

#[derive(Debug, PartialEq, Eq)]
pub enum ExprKind {
    ContractFunction(super::ContractEvidence),
    ContractCall {
        receiver: Box<TypedExpr>,
        evidence: super::ContractEvidence,
    },
    WithContracts {
        target: Box<TypedExpr>,
        evidence: Vec<super::ContractEvidence>,
    },
    Reference(ValueId),
    Constructor(TypeId),
    /// Decoded text to pass to the parser for the expression's type.
    ParseLiteral {
        text: Box<str>,
        scope: super::LiteralScope,
    },
    Specialized {
        target: Box<TypedExpr>,
        type_arguments: Vec<Type>,
    },
    Member {
        base: Box<TypedExpr>,
        member: MemberId,
        type_arguments: Vec<Type>,
    },
    Ascribed(Box<TypedExpr>),
    Array(Vec<TypedExpr>),
    Body {
        result: Box<TypedExpr>,
        bindings: Arc<[LocalBinding]>,
    },
    Lambda {
        parameters: Vec<ValueId>,
        body: Box<TypedExpr>,
    },
    Call {
        callee: Box<TypedExpr>,
        type_arguments: Vec<Type>,
        arguments: Vec<TypedExpr>,
    },
    Match {
        arguments: Vec<TypedExpr>,
        branches: Vec<TypedExpr>,
        unreachable_branches: Vec<Option<Cursor>>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MemberId {
    pub(super) owner: TypeId,
    pub(super) index: usize,
}

#[derive(Debug, PartialEq, Eq)]
pub struct MemberDeclaration {
    pub name: Box<str>,
    pub type_parameters: Vec<syntax::TypeParameter>,
    pub ty: Type,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct CheckedMembers {
    pub(super) native_constructor: Option<Vec<Type>>,
    pub(super) members: Vec<MemberDeclaration>,
    pub(super) definition: Option<TypeDefinition>,
}

impl CheckedMembers {
    pub(super) fn constructor_parameters(&self) -> Vec<Type> {
        match &self.definition {
            Some(definition) => definition
                .parameters
                .iter()
                .map(|(_, ty)| ty.clone())
                .collect(),
            None => self
                .native_constructor
                .clone()
                .expect("a resolved constructor is declared"),
        }
    }

    pub(super) fn member(&self, name: &str) -> Option<(usize, &MemberDeclaration)> {
        self.members
            .iter()
            .enumerate()
            .find(|(_, member)| member.name.as_ref() == name)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct TypeDefinition {
    pub parameters: Vec<(ValueId, Type)>,
    pub bindings: Vec<LocalBinding>,
}

#[derive(Debug, PartialEq, Eq)]
pub struct BindingType {
    pub name: Box<str>,
    pub ty: Type,
}

#[derive(Debug, PartialEq, Eq)]
pub struct BindingTypes {
    declarations: Vec<TypeDeclaration>,
    pub bindings: Vec<BindingType>,
}

impl BindingTypes {
    pub(super) fn new(declarations: Vec<TypeDeclaration>, bindings: Vec<BindingType>) -> Self {
        Self {
            declarations,
            bindings,
        }
    }

    pub fn type_name(&self, id: TypeId) -> Option<&str> {
        self.type_declaration(id)
            .map(|declaration| declaration.name.as_ref())
    }

    pub fn type_declaration(&self, id: TypeId) -> Option<&TypeDeclaration> {
        self.declarations.get(id.0)
    }
}
