use super::optional::apply_optional;
use super::{Rule, sealed};
use crate::ito::ParseError;
use crate::ito::lexer::Lexer;

pub struct List<A, T, S, B>(A, T, S, B);

/// Read a delimited list, allowing a separator immediately before the closing delimiter.
pub const fn list<A: Rule, T: Rule, S: Rule, B: Rule>(
    open: A,
    item: T,
    separator: S,
    close: B,
) -> List<A, T, S, B> {
    List(open, item, separator, close)
}

impl<A: Rule, T: Rule, S: Rule, B: Rule> sealed::Sealed for List<A, T, S, B> {}
impl<A: Rule, T: Rule, S: Rule, B: Rule> Rule for List<A, T, S, B> {
    type Output = Vec<T::Output>;

    fn apply(&self, tokens: &mut Lexer<'_, '_>) -> Result<Self::Output, ParseError> {
        let Self(open, item, separator, close) = self;
        open.apply(tokens)?;
        let mut items = Vec::new();
        while apply_optional(close, tokens)?.is_none() {
            let start = tokens.cursor();
            items.push(item.apply(tokens)?);
            if apply_optional(separator, tokens)?.is_none() {
                close.apply(tokens)?;
                break;
            }
            assert!(tokens.cursor() != start, "a list step must consume a token");
        }
        Ok(items)
    }
}

#[cfg(test)]
mod tests {
    use super::list;
    use crate::input::StrInput;
    use crate::ito::Cursor;
    use crate::ito::lexer::Lexer;
    use crate::ito::parser::ParseError;
    use crate::ito::parser::rule::Rule;
    use crate::ito::parser::rule::{CLOSE_BRACKET, OPEN_BRACKET, PIPE, WORD, sequence};

    #[test]
    fn pipe_can_separate_items_and_trail_the_last_one() {
        let words = list(OPEN_BRACKET, WORD, PIPE, CLOSE_BRACKET);
        let mut input = StrInput::new("[a|b|]");
        let items = words.apply(&mut Lexer::new(&mut input)).unwrap();
        assert_eq!(
            items,
            [
                ("a".into(), Cursor::default().advanced(['['])),
                ("b".into(), Cursor::default().advanced("[a|".chars()))
            ]
        );
    }

    #[test]
    fn a_trailing_separator_must_match_the_whole_rule() {
        let separator = sequence![PIPE, PIPE];
        let words = list(OPEN_BRACKET, WORD, separator, CLOSE_BRACKET);
        let mut input = StrInput::new("[a||]");
        assert_eq!(
            words.apply(&mut Lexer::new(&mut input)).unwrap(),
            [("a".into(), Cursor::default().advanced(['[']))]
        );

        let mut input = StrInput::new("[a|]");
        let error = words.apply(&mut Lexer::new(&mut input)).unwrap_err();
        let ParseError::Unexpected { expected, cursor } = error else {
            panic!("expected a missing separator token, got {error:?}");
        };
        assert_eq!(
            (expected, cursor),
            ("|".into(), Cursor::default().advanced("[a|".chars()))
        );
    }
}
