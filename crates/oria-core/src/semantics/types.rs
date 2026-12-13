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

#[derive(Debug, PartialEq, Eq)]
pub struct TypeDeclaration {
    pub name: Box<str>,
    pub parameter_count: usize,
    pub has_literal_parser: bool,
}
