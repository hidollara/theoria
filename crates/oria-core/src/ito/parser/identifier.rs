use super::error::ParseError;
use super::rule::{DOT, Rule, WORD, expecting, map, repeated, sequence, try_map};
use crate::syntax::{Identifier, QualifiedName};

pub(super) static IDENTIFIER: &dyn Rule<Output = Identifier> =
    &try_map(expecting(WORD, "an identifier"), |(text, cursor)| {
        Identifier::new(text)
            .map(|name| name.with_cursor(cursor))
            .map_err(|error| ParseError::expected(error.expected, cursor))
    });

pub(super) static QUALIFIED_NAME: &dyn Rule<Output = QualifiedName> = &map(
    sequence![
        &IDENTIFIER,
        repeated(map(sequence![DOT, &IDENTIFIER], |(_, part)| part)),
    ],
    |(head, tail)| QualifiedName::new(head, tail),
);
