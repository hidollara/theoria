use super::attribute::attributed;
use super::identifier::{IDENTIFIER, QUALIFIED_NAME};
use super::rule::{
    AMPERSAND, ASTERISK, CLOSE_ANGLE, CLOSE_BRACKET, CLOSE_PAREN, COLON, COMMA, EXCLAMATION,
    OPEN_ANGLE, OPEN_BRACKET, OPEN_PAREN, PIPE, Rule, choice, expecting, list, map, optional,
    repeated, sequence,
};
use super::util::{delimited, separated};
use crate::syntax::{ContractRef, NamedType, Type, TypeArgument, TypeParameter};

pub(super) static TYPE: &dyn Rule<Output = Type> = &map(
    sequence![
        &TERM,
        repeated(map(sequence![PIPE, &TERM], |(_, term)| term))
    ],
    |(first, rest)| {
        if rest.is_empty() {
            first
        } else {
            Type::Union(std::iter::once(first).chain(rest).collect())
        }
    },
);

static TERM: &dyn Rule<Output = Type> = &{
    static ARRAY: &dyn Rule<Output = Type> = &{
        map(sequence![ASTERISK, &TERM], |(_, element)| {
            Type::Array(Box::new(element))
        })
    };
    static GROUP: &dyn Rule<Output = Type> = &{
        map(delimited(OPEN_PAREN, &TYPE, CLOSE_PAREN), |inner| {
            Type::Group(Box::new(inner))
        })
    };
    static FUNCTION: &dyn Rule<Output = Type> = &{
        map(
            sequence![
                list(OPEN_BRACKET, attributed(&TYPE), COMMA, CLOSE_BRACKET),
                &TYPE,
            ],
            |(parameters, result)| Type::Function {
                parameters,
                result: Box::new(result),
            },
        )
    };
    static NAMED: &dyn Rule<Output = Type> = &{
        map(
            sequence![&QUALIFIED_NAME, optional(&TYPE_ARGUMENTS)],
            |(name, arguments)| Type::Named(NamedType { name, arguments }),
        )
    };
    choice([&ARRAY, &GROUP, &FUNCTION, &NAMED])
};

pub(super) static TYPE_ARGUMENTS: &dyn Rule<Output = Vec<TypeArgument>> = &list(
    OPEN_ANGLE,
    expecting(
        choice([
            &map(EXCLAMATION, |_| TypeArgument::Bottom),
            &map(&TYPE, |ty| {
                if let Type::Named(NamedType {
                    name,
                    arguments: None,
                }) = &ty
                    && let [name] = name.as_slice()
                    && name.as_str() == "_"
                {
                    TypeArgument::Infer(name.cursor.expect("a parsed identifier has a cursor"))
                } else {
                    TypeArgument::Type(ty)
                }
            }),
        ]),
        "a type argument",
    ),
    COMMA,
    CLOSE_ANGLE,
);

pub(super) static CONTRACT_REF: &dyn Rule<Output = ContractRef> = &map(
    sequence![&QUALIFIED_NAME, optional(&TYPE_ARGUMENTS)],
    |(name, arguments)| ContractRef { name, arguments },
);

pub(super) static TYPE_PARAMETERS: &dyn Rule<Output = Vec<TypeParameter>> =
    &list(OPEN_ANGLE, type_parameter(), COMMA, CLOSE_ANGLE);

const fn type_parameter() -> impl Rule<Output = TypeParameter> {
    let bounds = sequence![COLON, separated(&CONTRACT_REF, AMPERSAND)];
    map(
        sequence![&IDENTIFIER, optional(bounds)],
        |(name, bounds)| TypeParameter {
            name,
            bounds: bounds.map(|(_, bounds)| bounds).unwrap_or_default(),
        },
    )
}
