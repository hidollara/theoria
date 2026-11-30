use super::identifier::identifier;
use super::rule::{Rule, adjacent, choice, optional, repeated, sequence, symbol};
use super::string::string;
use super::util::delimited;
use crate::ito::lexer::Symbol;
use crate::syntax::{Attribute, AttributeArg, Attributed};

pub(super) fn attributed<T: 'static>(item: Rule<T>) -> Rule<Attributed<T>> {
    sequence![repeated(attribute()), item].map(|(attributes, item)| Attributed { attributes, item })
}

fn attribute() -> Rule<Attribute> {
    sequence![
        symbol(Symbol::At),
        adjacent(),
        identifier(),
        optional(delimited(
            sequence![adjacent(), symbol(Symbol::OpenParen)],
            choice([
                identifier().map(AttributeArg::Identifier),
                string().map(AttributeArg::String),
            ]),
            symbol(Symbol::CloseParen),
        )),
    ]
    .map(|(_, _, name, argument)| Attribute { name, argument })
}
