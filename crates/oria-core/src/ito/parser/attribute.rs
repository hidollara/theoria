use super::identifier::identifier;
use super::rule::{Rule, adjacent, choice, optional, repeated, sequence, symbol};
use super::util::{delimited, string};
use crate::ito::lexer::Symbol;
use crate::syntax::{Attribute, AttributeArg, Attributed, Expr};

pub(super) fn attributed<T: 'static>(
    attribute: Rule<Attribute>,
    item: Rule<T>,
) -> Rule<Attributed<T>> {
    sequence![repeated(attribute), item].map(|(attributes, item)| Attributed { attributes, item })
}

pub(super) fn attribute(expr: Rule<Expr>) -> Rule<Attribute> {
    sequence![
        symbol(Symbol::At),
        adjacent(),
        identifier(),
        optional(delimited(
            sequence![adjacent(), symbol(Symbol::OpenParen)],
            choice([
                identifier().map(AttributeArg::Identifier),
                string().map(AttributeArg::String),
                sequence![symbol(Symbol::Equal), expr]
                    .map(|(_, expr)| AttributeArg::Expr(Box::new(expr))),
            ]),
            symbol(Symbol::CloseParen),
        )),
    ]
    .map(|(_, _, name, argument)| Attribute { name, argument })
}
