use super::{Type, ValueId};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ContractId(pub(super) usize);

#[derive(Debug, PartialEq, Eq)]
pub struct ContractDeclaration {
    pub name: Box<str>,
    pub parameter_count: usize,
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

#[derive(Debug, PartialEq, Eq)]
pub struct ContractBound {
    /// Position of the constrained parameter in the implementation.
    pub parameter: usize,
    pub contract: ContractId,
    pub arguments: Vec<Type>,
}
