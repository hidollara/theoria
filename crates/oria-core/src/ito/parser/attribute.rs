use super::expr::EXPR;
use super::identifier::IDENTIFIER;
use super::rule::{
    ADJACENT, AT, CLOSE_PAREN, EQUAL, OPEN_PAREN, Rule, choice, map, optional, repeated, sequence,
};
use super::util::{STRING, delimited};
use crate::syntax::{Attribute, AttributeArg, Attributed};

pub(super) const fn attributed<R: Rule>(item: R) -> impl Rule<Output = Attributed<R::Output>> {
    map(
        sequence![repeated(&ATTRIBUTE), item],
        |(attributes, item)| Attributed { attributes, item },
    )
}

static ATTRIBUTE: &dyn Rule<Output = Attribute> = &map(
    sequence![
        AT,
        ADJACENT,
        &IDENTIFIER,
        optional(delimited(
            sequence![ADJACENT, OPEN_PAREN],
            choice([
                &map(&IDENTIFIER, AttributeArg::Identifier),
                &map(&STRING, AttributeArg::String),
                &map(sequence![EQUAL, &EXPR], |(_, expr)| {
                    AttributeArg::Expr(Box::new(expr))
                }),
            ]),
            CLOSE_PAREN,
        )),
    ],
    |(_, _, name, argument)| Attribute { name, argument },
);
