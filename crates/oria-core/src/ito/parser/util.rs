use super::error::ParseError;
use super::rule::{QUOTED_TEXT, Rule, map, repeated, sequence, try_map};
use crate::ito::Cursor;

pub(super) const fn delimited<A: Rule, T: Rule, B: Rule>(
    open: A,
    body: T,
    close: B,
) -> impl Rule<Output = T::Output> {
    map(sequence![open, body, close], |(_, body, _)| body)
}

/// Read one or more items with a separator between adjacent items.
pub(super) const fn separated<T: Rule + Copy, S: Rule>(
    item: T,
    separator: S,
) -> impl Rule<Output = Vec<T::Output>> {
    let rest = repeated(map(sequence![separator, item], |(_, value)| value));
    map(sequence![item, rest], |(first, rest)| {
        std::iter::once(first).chain(rest).collect()
    })
}

pub(super) static STRING: &dyn Rule<Output = Box<str>> =
    &try_map(QUOTED_TEXT, |(text, cursor)| decode_string(&text, cursor));

fn decode_string(text: &str, start: Cursor) -> Result<Box<str>, ParseError> {
    let mut decoded = String::with_capacity(text.len());
    let mut chars = text.char_indices();
    while let Some((offset, ch)) = chars.next() {
        decoded.push(if ch == '\\' {
            match chars.next().map(|(_, ch)| ch) {
                Some('"') => '"',
                Some('\\') => '\\',
                Some('n') => '\n',
                Some('r') => '\r',
                Some('t') => '\t',
                _ => {
                    return Err(ParseError::expected(
                        "a valid string escape",
                        start.advanced(text[..offset].chars()),
                    ));
                }
            }
        } else {
            ch
        });
    }
    Ok(decoded.into_boxed_str())
}

#[cfg(test)]
mod tests {
    use super::{delimited, separated};
    use crate::input::StrInput;
    use crate::ito::Cursor;
    use crate::ito::lexer::Lexer;
    use crate::ito::parser::ParseError;
    use crate::ito::parser::rule::Rule;
    use crate::ito::parser::rule::{CLOSE_BRACKET, OPEN_BRACKET, PIPE, WORD};

    #[test]
    fn between_requires_an_item_after_the_separator() {
        let words = delimited(OPEN_BRACKET, separated(&WORD, PIPE), CLOSE_BRACKET);
        let mut input = StrInput::new("[a|b]");
        let items = words.apply(&mut Lexer::new(&mut input)).unwrap();
        assert_eq!(
            items,
            [
                ("a".into(), Cursor::default().advanced(['['])),
                ("b".into(), Cursor::default().advanced("[a|".chars()))
            ]
        );

        let mut input = StrInput::new("[a|]");
        let error = words.apply(&mut Lexer::new(&mut input)).unwrap_err();
        let ParseError::Unexpected { expected, cursor } = error else {
            panic!("expected a missing word, got {error:?}");
        };
        assert_eq!(
            (expected, cursor),
            ("a word".into(), Cursor::default().advanced("[a|".chars()))
        );
    }
}
