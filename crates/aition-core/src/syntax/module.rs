use super::attribute::Attributed;
use super::expr::{BindingDefinition, Expr, Parameter};
use super::name::{Identifier, QualifiedName};
use super::types::{ContractRef, Type, TypeParameter};

/// The contents of a module, with items in source order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Module {
    pub items: Vec<Attributed<ModuleItem>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ModuleItem {
    /// An inline module, such as `module controls { ... }`.
    Module { name: Identifier, body: Module },
    /// An external module declaration, such as `@import("./ui.ito") module ui`.
    ExternalModule { name: Identifier },
    /// An alias, such as `alias Card = panels.Panel`.
    Alias {
        name: Identifier,
        parameters: Option<Vec<TypeParameter>>,
        target: QualifiedName,
        type_arguments: Option<Vec<Type>>,
    },
    /// A module-level binding declaration or definition.
    Binding {
        name: Identifier,
        parameters: Option<Vec<TypeParameter>>,
        body: BindingBody,
    },
    /// A type declaration or definition.
    Type {
        name: Identifier,
        parameters: Option<Vec<TypeParameter>>,
        body: TypeBody,
    },
    /// A contract such as `contract eq<Rhs>: [Rhs] Bool`.
    Contract {
        name: Identifier,
        parameters: Option<Vec<TypeParameter>>,
        result: Type,
    },
    /// A contract implementation, such as `impl Panel: drawingOf`.
    Impl {
        parameters: Option<Vec<TypeParameter>>,
        target: Type,
        contract: ContractRef,
        /// An omitted body declares an implementation provided externally.
        body: Option<Expr>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TypeBody {
    Declaration {
        /// An explicit `[]` declares a zero-argument constructor.
        constructor: Option<Vec<Attributed<Type>>>,
        members: Vec<Attributed<TypeMember>>,
    },
    Definition {
        constructor: Vec<Attributed<Parameter>>,
        bindings: Vec<Attributed<BindingDefinition>>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BindingBody {
    Declaration(Type),
    Definition(Expr),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TypeMember {
    pub name: Identifier,
    pub parameters: Option<Vec<TypeParameter>>,
    pub ty: Type,
}
