use super::attribute::attributed;
use super::identifier::{identifier, qualified_name};
use super::rule::{Rule, choice, list, optional, recursive, repeated, sequence, symbol};
use super::util::{delimited, separated};
use crate::ito::lexer::Symbol;
use crate::syntax::{Attribute, Attributed, ContractRef, NamedType, Type, TypeParameter};

pub(super) fn ty(attribute: Rule<Attribute>) -> Rule<Type> {
    recursive(|ty_ref| {
        let parameter = attributed(attribute, ty_ref.clone());
        let term = term(ty_ref, parameter);
        let terms = sequence![
            term.clone(),
            repeated(sequence![symbol(Symbol::Pipe), term].map(|(_, ty)| ty)),
        ];
        terms.map(|(first, rest)| {
            if rest.is_empty() {
                return first;
            }
            Type::Union(std::iter::once(first).chain(rest).collect())
        })
    })
}

fn term(ty: Rule<Type>, parameter: Rule<Attributed<Type>>) -> Rule<Type> {
    use Symbol::{Asterisk, CloseParen, OpenParen};

    recursive(|term| {
        let array = sequence![symbol(Asterisk), term];
        let group = delimited(symbol(OpenParen), ty.clone(), symbol(CloseParen));
        choice([
            array.map(|(_, element)| Type::Array(Box::new(element))),
            group.map(|inner| Type::Group(Box::new(inner))),
            function_type(parameter, ty.clone()),
            named_type(ty).map(Type::Named),
        ])
    })
}

fn function_type(parameter: Rule<Attributed<Type>>, result: Rule<Type>) -> Rule<Type> {
    use Symbol::{CloseBracket, Comma, OpenBracket};

    sequence![
        list(
            symbol(OpenBracket),
            parameter,
            symbol(Comma),
            symbol(CloseBracket)
        ),
        result,
    ]
    .map(|(parameters, result)| Type::Function {
        parameters,
        result: Box::new(result),
    })
}

pub(super) fn type_arguments(ty: Rule<Type>) -> Rule<Vec<Type>> {
    use Symbol::{CloseAngle, Comma, OpenAngle};
    list(symbol(OpenAngle), ty, symbol(Comma), symbol(CloseAngle))
}

fn named_type(ty: Rule<Type>) -> Rule<NamedType> {
    sequence![qualified_name(), optional(type_arguments(ty))]
        .map(|(name, arguments)| NamedType { name, arguments })
}

pub(super) fn contract_ref(ty: Rule<Type>) -> Rule<ContractRef> {
    sequence![qualified_name(), optional(type_arguments(ty))]
        .map(|(name, arguments)| ContractRef { name, arguments })
}

pub(super) fn type_parameters(ty: Rule<Type>) -> Rule<Vec<TypeParameter>> {
    list(
        symbol(Symbol::OpenAngle),
        type_parameter(ty),
        symbol(Symbol::Comma),
        symbol(Symbol::CloseAngle),
    )
}

fn type_parameter(ty: Rule<Type>) -> Rule<TypeParameter> {
    let bounds = sequence![
        symbol(Symbol::Colon),
        separated(contract_ref(ty), symbol(Symbol::Ampersand)),
    ];
    sequence![identifier(), optional(bounds)].map(|(name, bounds)| TypeParameter {
        name,
        bounds: bounds.map(|(_, bounds)| bounds).unwrap_or_default(),
    })
}
