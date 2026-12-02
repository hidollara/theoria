use super::{Rule, sealed};
use crate::ito::ParseError;
use crate::ito::lexer::Lexer;

pub struct Optional<R>(R);

/// An unconsumed mismatch means the optional part is absent.
pub const fn optional<R: Rule>(rule: R) -> Optional<R> {
    Optional(rule)
}

impl<R: Rule> sealed::Sealed for Optional<R> {}
impl<R: Rule> Rule for Optional<R> {
    type Output = Option<R::Output>;

    fn apply(&self, tokens: &mut Lexer<'_, '_>) -> Result<Self::Output, ParseError> {
        apply_optional(&self.0, tokens)
    }
}

pub(super) fn apply_optional<R: Rule>(
    rule: &R,
    tokens: &mut Lexer<'_, '_>,
) -> Result<Option<R::Output>, ParseError> {
    let start = tokens.cursor();
    match rule.apply(tokens) {
        Ok(value) => Ok(Some(value)),
        Err(ParseError::Unexpected { .. }) if tokens.cursor() == start => Ok(None),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::optional;
    use crate::input::StrInput;
    use crate::ito::lexer::Lexer;
    use crate::ito::parser::error::ParseError;
    use crate::ito::parser::rule::Rule;
    use crate::ito::parser::rule::{CLOSE_PAREN, COMMA, EOI, OPEN_PAREN, sequence};

    #[test]
    fn eoi_can_match_without_consuming_a_token() {
        let mut input = StrInput::new("");
        let mut tokens = Lexer::new(&mut input);
        assert_eq!(optional(EOI).apply(&mut tokens).unwrap(), Some(()));
        assert_eq!(tokens.cursor().offset, 0);
    }

    #[test]
    fn a_nested_mismatch_is_relative_to_each_optional_rule() {
        let pair = optional(sequence![OPEN_PAREN, optional(COMMA), CLOSE_PAREN]);
        let mut input = StrInput::new(")(");
        let mut tokens = Lexer::new(&mut input);
        assert_eq!(pair.apply(&mut tokens).unwrap(), None);
        CLOSE_PAREN.apply(&mut tokens).unwrap();
        let error = pair.apply(&mut tokens).unwrap_err();
        assert!(matches!(error, ParseError::Unexpected { expected, cursor }
                    if expected == ")" && cursor.offset == 2));
    }
}
