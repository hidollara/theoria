use super::expr::Expr;
use super::name::Identifier;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Attributed<T> {
    pub attributes: Vec<Attribute>,
    pub item: T,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Attribute {
    pub name: Identifier,
    pub argument: Option<AttributeArg>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AttributeArg {
    Identifier(Identifier),
    String(Box<str>),
    Expr(Box<Expr>),
}
