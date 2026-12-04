#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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
    /// A type computed by a match whose inputs depend on type parameters.
    Match(Box<MatchType>),
}

#[derive(Debug, PartialEq, Eq)]
pub struct TypeDeclaration {
    pub name: Box<str>,
    pub parameter_count: usize,
}

/// A match type that is evaluated once the input types and patterns are concrete.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MatchType {
    pub(super) inputs: Vec<Type>,
    pub(super) patterns: Vec<Vec<Option<Type>>>,
    pub(super) projection: MatchProjection,
    pub(super) upper: Type,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum MatchProjection {
    /// The input at this index after matching the last stored pattern.
    MatchedInput(usize),
    Result(Vec<Option<Type>>),
}
