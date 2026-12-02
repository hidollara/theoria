use super::super::error::ParseError;
use super::super::identifier::{IDENTIFIER, QUALIFIED_NAME};
use super::super::rule::{
    ADJACENT, CLOSE_ANGLE, EQUAL, OPEN_ANGLE, Rule, SLASH, choice, map, repeated, sequence, try_map,
};
use super::{BODY, LITERAL};
use crate::ito::Cursor;
use crate::syntax::{Expr, Identifier, QualifiedName, Tag, TagArgument};

static TEXT_OR_BODY: &dyn Rule<Output = Expr> = &choice([&LITERAL, &map(&BODY, Expr::Body)]);

pub(super) static TAG_AFTER_OPEN: &dyn Rule<Output = Tag> = &{
    let argument = map(
        sequence![&IDENTIFIER, EQUAL, &TEXT_OR_BODY],
        |(name, _, value)| TagArgument { name, value },
    );
    let self_closing = &const { map(sequence![SLASH, ADJACENT, CLOSE_ANGLE], |_| None) };

    static PAIRED: &dyn Rule<Output = Option<(Vec<Expr>, QualifiedName, Cursor)>> = &{
        // Consume each '<' before distinguishing a child tag from the closing tag.
        let children = map(
            sequence![
                repeated(&TEXT_OR_BODY),
                OPEN_ANGLE,
                repeated(sequence![
                    &TAG_AFTER_OPEN,
                    repeated(&TEXT_OR_BODY),
                    OPEN_ANGLE
                ]),
            ],
            |(mut children, _, nested)| {
                for (tag, following, _) in nested {
                    children.push(Expr::Tag(tag));
                    children.extend(following);
                }
                children
            },
        );
        let closing = map(
            sequence![
                ADJACENT,
                SLASH,
                ADJACENT,
                &QUALIFIED_NAME,
                ADJACENT,
                CLOSE_ANGLE,
            ],
            |(_, slash, _, name, _, _)| (name, slash.advanced(['/'])),
        );
        map(
            sequence![CLOSE_ANGLE, children, closing],
            |(_, children, (name, cursor))| Some((children, name, cursor)),
        )
    };

    try_map(
        sequence![
            ADJACENT,
            &QUALIFIED_NAME,
            repeated(argument),
            choice([self_closing, &PAIRED]),
        ],
        |(_, name, arguments, paired)| {
            let children = match paired {
                Some((children, closing, cursor)) => {
                    if !name
                        .as_slice()
                        .iter()
                        .map(Identifier::as_str)
                        .eq(closing.as_slice().iter().map(Identifier::as_str))
                    {
                        let expected = name
                            .as_slice()
                            .iter()
                            .map(Identifier::as_str)
                            .collect::<Vec<_>>()
                            .join(".");
                        return Err(ParseError::expected(
                            format_args!("closing tag </{expected}>"),
                            cursor,
                        ));
                    }
                    Some(children)
                }
                None => None,
            };
            Ok(Tag {
                name,
                arguments,
                children,
            })
        },
    )
};
