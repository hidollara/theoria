mod tag;

use self::tag::tag;
use super::attribute::{attribute, attributed};
use super::identifier::identifier;
use super::rule::{Rule, choice, list, optional, recursive, repeated, sequence, symbol};
use super::types::{ty, type_arguments, type_parameters};
use super::util::{delimited, string};
use crate::ito::lexer::Symbol::*;
use crate::syntax::{
    Attributed, BindingDefinition, Body, Expr, Lambda, NameReference, Parameter, Type,
};

enum Operation {
    Member(NameReference),
    Call(Vec<Expr>),
}

pub(super) fn expr() -> Rule<Expr> {
    recursive(|expr_ref| {
        let attribute = attribute(expr_ref.clone());
        let ty = ty(attribute.clone());
        let parameter = attributed(attribute.clone(), parameter(ty.clone()));
        let binding = attributed(attribute, binding_definition(expr_ref.clone(), ty.clone()));
        let lambda = lambda(parameter, expr_ref.clone());
        let body = body(expr_ref.clone(), binding).map(Expr::Body);
        let term = choice([
            name_reference(ty.clone()).map(Expr::Name),
            literal(),
            body.clone(),
            lambda.clone().map(Expr::Lambda),
            array(expr_ref.clone()),
            tag(body),
            type_match(expr_ref.clone(), lambda),
        ]);
        sequence![
            term,
            repeated(choice([member(ty.clone()), call(expr_ref)])),
            optional(sequence![symbol(Colon), ty]),
        ]
        .map(|(term, operations, annotation)| {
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
        })
    })
}

fn name_reference(ty: Rule<Type>) -> Rule<NameReference> {
    sequence![identifier(), optional(type_arguments(ty))].map(|(name, type_arguments)| {
        NameReference {
            name,
            type_arguments,
        }
    })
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

fn type_match(expr: Rule<Expr>, branch: Rule<Lambda>) -> Rule<Expr> {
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
            branch,
            symbol(Comma),
            symbol(CloseBracket)
        ),
    ]
    .map(|(_, arguments, branches)| Expr::Match {
        arguments,
        branches,
    })
}

fn member(ty: Rule<Type>) -> Rule<Operation> {
    sequence![symbol(Dot), name_reference(ty)].map(|(_, name)| Operation::Member(name))
}

fn call(expr: Rule<Expr>) -> Rule<Operation> {
    list(symbol(OpenParen), expr, symbol(Comma), symbol(CloseParen)).map(Operation::Call)
}

fn body(expr: Rule<Expr>, binding: Rule<Attributed<BindingDefinition>>) -> Rule<Body> {
    let bindings = optional(delimited(
        symbol(OpenBrace),
        repeated(binding),
        symbol(CloseBrace),
    ));
    let result = delimited(symbol(OpenParen), expr, symbol(CloseParen));
    sequence![result, bindings].map(|(result, bindings)| Body {
        result: Box::new(result),
        bindings,
    })
}

pub(super) fn binding_definition(expr: Rule<Expr>, ty: Rule<Type>) -> Rule<BindingDefinition> {
    sequence![
        identifier(),
        optional(type_parameters(ty)),
        symbol(Equal),
        expr
    ]
    .map(|(name, parameters, _, expr)| BindingDefinition {
        name,
        parameters,
        expr,
    })
}

fn lambda(parameter: Rule<Attributed<Parameter>>, expr: Rule<Expr>) -> Rule<Lambda> {
    let parameters = list(
        symbol(OpenBracket),
        parameter,
        symbol(Comma),
        symbol(CloseBracket),
    );
    sequence![parameters, expr].map(|(parameters, body)| Lambda {
        parameters,
        body: Box::new(body),
    })
}

pub(super) fn parameter(ty: Rule<Type>) -> Rule<Parameter> {
    sequence![identifier(), optional(sequence![symbol(Colon), ty])].map(|(name, annotation)| {
        Parameter {
            name,
            ty: annotation.map(|(_, ty)| ty),
        }
    })
}
