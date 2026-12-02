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
    static BODY_CANDIDATE: &dyn Rule<Output = Expr> = &{ map(&BODY, Expr::Body) };
    static ARRAY_CANDIDATE: &dyn Rule<Output = Expr> = &{
        map(
            sequence![ASTERISK, list(OPEN_PAREN, &EXPR, COMMA, CLOSE_PAREN)],
            |(_, items)| Expr::Array(items),
        )
    };
    static TAG_CANDIDATE: &dyn Rule<Output = Expr> = &{
        map(sequence![OPEN_ANGLE, &TAG_AFTER_OPEN], |(_, tag)| {
            Expr::Tag(tag)
        })
    };
    static TYPE_MATCH_CANDIDATE: &dyn Rule<Output = Expr> = &{
        map(
            sequence![
                QUESTION,
                list(OPEN_PAREN, &EXPR, COMMA, CLOSE_PAREN),
                list(OPEN_BRACKET, &LAMBDA, COMMA, CLOSE_BRACKET),
            ],
            |(_, arguments, branches)| Expr::Match {
                arguments,
                branches,
            },
        )
    };
    let term = choice([
        &map(&NAME_REFERENCE, Expr::Name),
        &LITERAL,
        &BODY_CANDIDATE,
        &map(&LAMBDA, Expr::Lambda),
        &ARRAY_CANDIDATE,
        &TAG_CANDIDATE,
        &TYPE_MATCH_CANDIDATE,
    ]);
    static MEMBER_CANDIDATE: &dyn Rule<Output = Operation> = &{
        map(sequence![DOT, &NAME_REFERENCE], |(_, name)| {
            Operation::Member(name)
        })
    };
    static CALL_CANDIDATE: &dyn Rule<Output = Operation> =
        &{ map(list(OPEN_PAREN, &EXPR, COMMA, CLOSE_PAREN), Operation::Call) };
    map(
        sequence![
            term,
            repeated(choice([&MEMBER_CANDIDATE, &CALL_CANDIDATE])),
            optional(sequence![COLON, &TYPE])
        ],
        |(term, operations, annotation)| {
            let expr = operations.into_iter().fold(term, |base, op| match op {
                Operation::Member(name) => Expr::Member {
                    base: Box::new(base),
                    name,
                },
                Operation::Call(arguments) => Expr::Call {
                    callee: Box::new(base),
                    arguments,
                },
            });
            match annotation {
                Some((_, ty)) => Expr::Ascribed {
                    expr: Box::new(expr),
                    ty,
                },
                None => expr,
            }
        },
    )
};

static NAME_REFERENCE: &dyn Rule<Output = NameReference> = &map(
    sequence![&IDENTIFIER, optional(&TYPE_ARGUMENTS)],
    |(name, type_arguments)| NameReference {
        name,
        type_arguments,
    },
);

static LITERAL: &dyn Rule<Output = Expr> = &map(&STRING, Expr::Literal);

static BODY: &dyn Rule<Output = Body> = &{
    let result = delimited(OPEN_PAREN, &EXPR, CLOSE_PAREN);
    let bindings = optional(delimited(
        OPEN_BRACE,
        repeated(&BINDING_DEFINITION),
        CLOSE_BRACE,
    ));
    map(sequence![result, bindings], |(result, bindings)| Body {
        result: Box::new(result),
        bindings,
    })
};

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
