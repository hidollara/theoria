#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TypeId(pub(super) usize);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TypeTarget {
    Declaration(TypeId),
    /// Position in the binding's type parameter list.
    Parameter(usize),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Type {
    Named {
        target: TypeTarget,
        arguments: Vec<Type>,
    },
    Array(Box<Type>),
    Function {
        parameters: Vec<Type>,
        result: Box<Type>,
    },
    Union(Vec<Type>),
}

impl Type {
    pub(super) fn references_parameter(&self, matches: &impl Fn(usize) -> bool) -> bool {
        let has_parameter = |ty: &Self| ty.references_parameter(matches);
        match self {
            Self::Named { target, arguments } => {
                matches!(target, TypeTarget::Parameter(index) if matches(*index))
                    || arguments.iter().any(has_parameter)
            }
            Self::Array(element) => has_parameter(element),
            Self::Function { parameters, result } => {
                parameters.iter().any(has_parameter) || has_parameter(result)
            }
            Self::Union(items) => items.iter().any(has_parameter),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct TypeDeclaration {
    pub name: Box<str>,
    pub parameter_count: usize,
    pub bounds: Vec<super::ContractBound>,
    pub has_literal_parser: bool,
}
