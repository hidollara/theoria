mod tag;

use self::tag::tag;
use super::attribute::attributed;
use super::identifier::identifier;
use super::rule::{Rule, choice, list, optional, recursive, repeated, sequence, symbol};
use super::string::string;
use super::types::{ty, type_arguments, type_parameters};
use super::util::delimited;
use crate::ito::lexer::Symbol::*;
use crate::syntax::{BindingDefinition, Body, Expr, Identifier, Lambda, Parameter, Type};

enum Operation {
    Member(Identifier, Option<Vec<Type>>),
    Call(Vec<Expr>),
}

pub(super) fn expr() -> Rule<Expr> {
    recursive(|expr| {
        sequence![
            term(expr.clone()),
            repeated(choice([member(), call(expr)])),
            optional(sequence![symbol(Colon), ty()]),
        ]
        .map(|(term, operations, annotation)| {
            let expr = operations.into_iter().fold(term, |base, op| match op {
                Operation::Member(name, arguments) => with_type_arguments(
                    Expr::Member {
                        base: Box::new(base),
                        name,
                    },
                    arguments,
                ),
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
        })
    })
}

fn term(expr: Rule<Expr>) -> Rule<Expr> {
    choice([
        name(),
        literal(),
        body(expr.clone()).map(Expr::Body),
        lambda(expr.clone()).map(Expr::Lambda),
        array(expr.clone()),
        tag(expr.clone()),
        type_match(expr),
    ])
}

fn name() -> Rule<Expr> {
    sequence![identifier(), optional(type_arguments(ty()))]
        .map(|(name, arguments)| with_type_arguments(Expr::Name(name), arguments))
}

fn with_type_arguments(base: Expr, arguments: Option<Vec<Type>>) -> Expr {
    match arguments {
        Some(arguments) => Expr::TypeApplication {
            base: Box::new(base),
            arguments,
        },
        None => base,
    }
}

fn literal() -> Rule<Expr> {
    string().map(Expr::Literal)
}

fn array(expr: Rule<Expr>) -> Rule<Expr> {
    sequence![
        symbol(Asterisk),
        list(symbol(OpenParen), expr, symbol(Comma), symbol(CloseParen)),
    ]
    .map(|(_, items)| Expr::Array(items))
}

fn type_match(expr: Rule<Expr>) -> Rule<Expr> {
    sequence![
        symbol(Question),
        list(
            symbol(OpenParen),
            expr.clone(),
            symbol(Comma),
            symbol(CloseParen)
        ),
        list(
            symbol(OpenBracket),
            lambda(expr),
            symbol(Comma),
            symbol(CloseBracket)
        ),
    ]
    .map(|(_, arguments, branches)| Expr::Match {
        arguments,
        branches,
    })
}

fn member() -> Rule<Operation> {
    sequence![symbol(Dot), identifier(), optional(type_arguments(ty()))]
        .map(|(_, name, arguments)| Operation::Member(name, arguments))
}

fn call(expr: Rule<Expr>) -> Rule<Operation> {
    list(symbol(OpenParen), expr, symbol(Comma), symbol(CloseParen)).map(Operation::Call)
}

fn body(expr: Rule<Expr>) -> Rule<Body> {
    let bindings = optional(delimited(
        symbol(OpenBrace),
        repeated(attributed(binding_definition(expr.clone()))),
        symbol(CloseBrace),
    ));
    let result = delimited(symbol(OpenParen), expr, symbol(CloseParen));
    sequence![result, bindings].map(|(result, bindings)| Body {
        result: Box::new(result),
        bindings,
    })
}

pub(super) fn binding_definition(expr: Rule<Expr>) -> Rule<BindingDefinition> {
    sequence![
        identifier(),
        optional(type_parameters()),
        symbol(Equal),
        expr
    ]
    .map(|(name, parameters, _, expr)| BindingDefinition {
        name,
        parameters,
        expr,
    })
}

fn lambda(expr: Rule<Expr>) -> Rule<Lambda> {
    let parameters = list(
        symbol(OpenBracket),
        attributed(parameter()),
        symbol(Comma),
        symbol(CloseBracket),
    );
    sequence![parameters, expr].map(|(parameters, body)| Lambda {
        parameters,
        body: Box::new(body),
    })
}

pub(super) fn parameter() -> Rule<Parameter> {
    sequence![identifier(), optional(sequence![symbol(Colon), ty()])].map(|(name, annotation)| {
        Parameter {
            name,
            ty: annotation.map(|(_, ty)| ty),
        }
    })
}
