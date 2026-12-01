use super::error::ParseError;
use super::rule::{Rule, quoted_text, repeated, sequence};
use crate::ito::Cursor;

pub(super) fn delimited<A: 'static, T: 'static, B: 'static>(
    open: Rule<A>,
    body: Rule<T>,
    close: Rule<B>,
) -> Rule<T> {
    sequence![open, body, close].map(|(_, body, _)| body)
}

/// Read one or more items with a separator between adjacent items.
pub(super) fn separated<T: 'static, S: 'static>(item: Rule<T>, separator: Rule<S>) -> Rule<Vec<T>> {
    let rest = repeated(sequence![separator, item.clone()].map(|(_, value)| value));
    sequence![item, rest].map(|(first, rest)| std::iter::once(first).chain(rest).collect())
}

pub(super) fn string() -> Rule<Box<str>> {
    quoted_text().try_map(|(text, cursor)| decode_string(&text, cursor))
}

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
    use crate::ito::lexer::{Lexer, Symbol};
    use crate::ito::parser::ParseError;
    use crate::ito::parser::rule::{symbol, word};

    #[test]
    fn between_requires_an_item_after_the_separator() {
        use Symbol::{CloseBracket, OpenBracket, Pipe};

        let words = delimited(
            symbol(OpenBracket),
            separated(word(), symbol(Pipe)),
            symbol(CloseBracket),
        );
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
