mod tag;

use self::tag::TAG_AFTER_OPEN;
use super::attribute::attributed;
use super::identifier::IDENTIFIER;
use super::rule::{
    ASTERISK, CLOSE_BRACE, CLOSE_BRACKET, CLOSE_PAREN, COLON, COMMA, DOT, EQUAL, OPEN_ANGLE,
    OPEN_BRACE, OPEN_BRACKET, OPEN_PAREN, QUESTION, Rule, choice, list, map, optional, repeated,
    sequence,
};
use super::types::{TYPE, TYPE_ARGUMENTS, TYPE_PARAMETERS};
use super::util::{STRING, delimited};
use crate::syntax::{Attributed, BindingDefinition, Body, Expr, Lambda, NameReference, Parameter};

enum Operation {
    Member(NameReference),
    Call(Vec<Expr>),
}

pub(super) static EXPR: &dyn Rule<Output = Expr> = &{
    static NAME: &dyn Rule<Output = Expr> = &with_operations(map(&NAME_REFERENCE, Expr::Name));
    static QUOTED: &dyn Rule<Output = Expr> = &with_operations(&LITERAL);
    static ARRAY: &dyn Rule<Output = Expr> = &with_operations(map(
        sequence![ASTERISK, list(OPEN_PAREN, &EXPR, COMMA, CLOSE_PAREN)],
        |(_, items)| Expr::Array(items),
    ));
    static TAG: &dyn Rule<Output = Expr> =
        &with_operations(map(sequence![OPEN_ANGLE, &TAG_AFTER_OPEN], |(_, tag)| {
            Expr::Tag(tag)
        }));
    static TYPE_MATCH: &dyn Rule<Output = Expr> = &with_operations(map(
        sequence![
            QUESTION,
            list(OPEN_PAREN, &EXPR, COMMA, CLOSE_PAREN),
            list(OPEN_BRACKET, &LAMBDA, COMMA, CLOSE_BRACKET),
        ],
        |(_, arguments, branches)| Expr::Match {
            arguments,
            branches,
        },
    ));
    let expression = choice([
        &NAME,
        &QUOTED,
        &PARENTHESIZED_EXPRESSION,
        &map(&LAMBDA, Expr::Lambda),
        &ARRAY,
        &TAG,
        &TYPE_MATCH,
    ]);
    map(
        sequence![expression, optional(sequence![COLON, &TYPE])],
        |(expr, annotation)| match annotation {
            Some((_, ty)) => Expr::Ascribed {
                expr: Box::new(expr),
                ty,
            },
            None => expr,
        },
    )
};

static OPERATIONS: &dyn Rule<Output = Vec<Operation>> = &repeated(choice([
    &map(sequence![DOT, &NAME_REFERENCE], |(_, name)| {
        Operation::Member(name)
    }),
    &map(list(OPEN_PAREN, &EXPR, COMMA, CLOSE_PAREN), Operation::Call),
]));

const fn with_operations<R: Rule<Output = Expr>>(expression: R) -> impl Rule<Output = Expr> {
    map(sequence![expression, &OPERATIONS], |(base, operations)| {
        apply_operations(base, operations)
    })
}

fn apply_operations(base: Expr, operations: Vec<Operation>) -> Expr {
    operations
        .into_iter()
        .fold(base, |base, operation| match operation {
            Operation::Member(name) => Expr::Member {
                base: Box::new(base),
                name,
            },
            Operation::Call(arguments) => Expr::Call {
                callee: Box::new(base),
                arguments,
            },
        })
}

static NAME_REFERENCE: &dyn Rule<Output = NameReference> = &map(
    sequence![&IDENTIFIER, optional(&TYPE_ARGUMENTS)],
    |(name, type_arguments)| NameReference {
        name,
        type_arguments,
    },
);

static LITERAL: &dyn Rule<Output = Expr> = &map(&STRING, Expr::Literal);

static PARENTHESIZED: &dyn Rule<Output = Expr> = &delimited(OPEN_PAREN, &EXPR, CLOSE_PAREN);

static BINDINGS: &dyn Rule<Output = Vec<Attributed<BindingDefinition>>> =
    &delimited(OPEN_BRACE, repeated(&BINDING_DEFINITION), CLOSE_BRACE);

static PARENTHESIZED_EXPRESSION: &dyn Rule<Output = Expr> = &{
    enum Continuation {
        Bindings(Vec<Attributed<BindingDefinition>>),
        Operations(Vec<Operation>),
    }

    map(
        sequence![
            &PARENTHESIZED,
            choice([
                &map(&BINDINGS, Continuation::Bindings),
                &map(&OPERATIONS, Continuation::Operations),
            ]),
        ],
        |(result, continuation)| match continuation {
            Continuation::Bindings(bindings) => Expr::Body(Body {
                result: Box::new(result),
                bindings: Some(bindings),
            }),
            Continuation::Operations(operations) => apply_operations(
                Expr::Body(Body {
                    result: Box::new(result),
                    bindings: None,
                }),
                operations,
            ),
        },
    )
};

static BODY: &dyn Rule<Output = Body> = &map(
    sequence![&PARENTHESIZED, optional(&BINDINGS)],
    |(result, bindings)| Body {
        result: Box::new(result),
        bindings,
    },
);

static LAMBDA: &dyn Rule<Output = Lambda> = &{
    let parameters = list(OPEN_BRACKET, &PARAMETER, COMMA, CLOSE_BRACKET);
    map(sequence![parameters, &EXPR], |(parameters, body)| Lambda {
        parameters,
        body: Box::new(body),
    })
};

pub(super) static BINDING_DEFINITION: &dyn Rule<Output = Attributed<BindingDefinition>> =
    &attributed(map(
        sequence![&IDENTIFIER, optional(&TYPE_PARAMETERS), EQUAL, &EXPR],
        |(name, parameters, _, expr)| BindingDefinition {
            name,
            parameters,
            expr,
        },
    ));

pub(super) static PARAMETER: &dyn Rule<Output = Attributed<Parameter>> = &attributed(map(
    sequence![&IDENTIFIER, optional(sequence![COLON, &TYPE])],
    |(name, annotation)| Parameter {
        name,
        ty: annotation.map(|(_, ty)| ty),
    },
));
