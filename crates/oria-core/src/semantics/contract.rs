use super::{Type, ValueId};
use std::collections::HashMap;

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Contracts {
    pub(super) declarations: Vec<ContractDeclaration>,
    pub(super) implementations: Vec<ContractImplementation>,
    pub(super) bounds: HashMap<ValueId, Vec<ContractBound>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ContractId(pub(super) usize);

#[derive(Debug, PartialEq, Eq)]
pub struct ContractDeclaration {
    pub name: Box<str>,
    pub parameter_count: usize,
    pub bounds: Vec<ContractBound>,
    /// The result of applying the contract to its implicit receiver.
    pub result: Type,
}

#[derive(Debug, PartialEq, Eq)]
pub struct ContractImplementation {
    pub parameter_count: usize,
    pub bounds: Vec<ContractBound>,
    pub contract: ContractId,
    pub arguments: Vec<Type>,
    pub receiver: Type,
    pub function: ValueId,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContractBound {
    /// Position of the constrained parameter in the implementation.
    pub parameter: usize,
    pub contract: ContractId,
    pub arguments: Vec<Type>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ContractEvidence {
    Implementation {
        function: ValueId,
        type_arguments: Vec<Type>,
        bounds: Vec<Self>,
    },
    Parameter {
        parameter: usize,
        contract: ContractId,
        arguments: Vec<Type>,
    },
    Union(Vec<(Type, Self)>),
}
