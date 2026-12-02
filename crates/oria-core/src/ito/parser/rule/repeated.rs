use super::optional::apply_optional;
use super::{Rule, sealed};
use crate::ito::ParseError;
use crate::ito::lexer::Lexer;

pub struct Repeated<R>(R);

/// Read zero or more items iteratively, with one consuming item per step.
pub const fn repeated<R: Rule>(rule: R) -> Repeated<R> {
    Repeated(rule)
}

impl<R: Rule> sealed::Sealed for Repeated<R> {}
impl<R: Rule> Rule for Repeated<R> {
    type Output = Vec<R::Output>;

    fn apply(&self, tokens: &mut Lexer<'_, '_>) -> Result<Self::Output, ParseError> {
        let mut values = Vec::new();
        loop {
            let start = tokens.cursor();
            let Some(value) = apply_optional(&self.0, tokens)? else {
                return Ok(values);
            };
            assert!(
                tokens.cursor() != start,
                "a repeated rule must consume a token"
            );
            values.push(value);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::repeated;
    use crate::input::{ReaderInput, StrInput};
    use crate::ito::Cursor;
    use crate::ito::lexer::{LexError, Lexer};
    use crate::ito::parser::error::ParseError;
    use crate::ito::parser::rule::Rule;
    use crate::ito::parser::rule::{CLOSE_PAREN, COMMA, EOI, OPEN_PAREN, WORD, sequence};

    #[test]
    fn no_matching_item_returns_an_empty_list_without_advancing() {
        let mut input = StrInput::new("word");
        let mut tokens = Lexer::new(&mut input);
        let items = repeated(COMMA).apply(&mut tokens).unwrap();

        assert_eq!(items, []);
        assert_eq!(
            WORD.apply(&mut tokens).unwrap(),
            ("word".into(), Cursor::default())
        );
    }

    #[test]
    #[should_panic(expected = "a repeated rule must consume a token")]
    fn repeating_eoi_cannot_make_progress() {
        let mut input = StrInput::new("");
        let mut tokens = Lexer::new(&mut input);
        repeated(EOI).apply(&mut tokens).unwrap();
    }

    #[test]
    fn stops_before_the_first_nonmatching_token() {
        let mut input = StrInput::new(",,word");
        let mut tokens = Lexer::new(&mut input);
        let items = repeated(COMMA).apply(&mut tokens).unwrap();

        assert_eq!(
            items,
            [Cursor::default(), Cursor::default().advanced([','])]
        );
        assert_eq!(
            WORD.apply(&mut tokens).unwrap(),
            ("word".into(), Cursor::default().advanced(",,".chars()))
        );
    }

    #[test]
    fn missing_closing_paren_in_the_second_pair_is_an_error() {
        let paren_pair = sequence![OPEN_PAREN, CLOSE_PAREN];

        let text = "()(";
        let mut input = StrInput::new(text);
        let mut tokens = Lexer::new(&mut input);
        let error = repeated(paren_pair).apply(&mut tokens).unwrap_err();

        assert!(matches!(error, ParseError::Unexpected { expected, cursor }
                    if expected == ")" && cursor.offset == text.len()));
    }

    #[test]
    fn lexical_error_after_a_matched_item_is_reported() {
        let mut input = StrInput::new(",\"unfinished");
        let mut tokens = Lexer::new(&mut input);
        let error = repeated(COMMA).apply(&mut tokens).unwrap_err();

        assert!(matches!(
            error,
            ParseError::Lexical(LexError::UnterminatedString { .. })
        ));
        assert_eq!(error.cursor().offset, 1);
    }

    #[test]
    fn invalid_utf8_before_the_first_item_is_an_error() {
        let mut input = ReaderInput::new(&b"\xff"[..]);
        let mut tokens = Lexer::new(&mut input);
        let error = repeated(COMMA).apply(&mut tokens).unwrap_err();

        assert!(matches!(error, ParseError::Lexical(LexError::Input { .. })));
    }
}
