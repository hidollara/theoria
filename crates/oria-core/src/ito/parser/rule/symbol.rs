use super::super::error::ParseError;
use super::{Rule, sealed};
use crate::ito::Cursor;
use crate::ito::lexer::Lexer;
use crate::ito::lexer::{Symbol, Token};

macro_rules! symbol_rules {
    ($($name:ident = $symbol:ident),+ $(,)?) => {
        $(
            pub const $name: SymbolRule =
                SymbolRule(Symbol::$symbol);
        )+
    };
}

symbol_rules! {
    OPEN_PAREN = OpenParen,
    CLOSE_PAREN = CloseParen,
    OPEN_BRACKET = OpenBracket,
    CLOSE_BRACKET = CloseBracket,
    OPEN_BRACE = OpenBrace,
    CLOSE_BRACE = CloseBrace,
    OPEN_ANGLE = OpenAngle,
    CLOSE_ANGLE = CloseAngle,
    DOT = Dot,
    COMMA = Comma,
    COLON = Colon,
    EQUAL = Equal,
    AT = At,
    PIPE = Pipe,
    AMPERSAND = Ampersand,
    QUESTION = Question,
    EXCLAMATION = Exclamation,
    ASTERISK = Asterisk,
    SLASH = Slash,
}

pub struct SymbolRule(Symbol);
impl sealed::Sealed for SymbolRule {}
impl Rule for SymbolRule {
    type Output = Cursor;

    fn apply(&self, tokens: &mut Lexer<'_, '_>) -> Result<Cursor, ParseError> {
        let expected = self.0;
        if !matches!(tokens.peek()?, Some(Token::Symbol { symbol, .. }) if *symbol == expected) {
            return Err(ParseError::expected(expected, tokens.next_start()?));
        }
        let token = tokens.commit();
        Ok(token.cursor())
    }
}

#[cfg(test)]
mod tests {
    use super::{CLOSE_PAREN, OPEN_PAREN};
    use crate::input::StrInput;
    use crate::ito::Cursor;
    use crate::ito::lexer::Lexer;
    use crate::ito::parser::rule::Rule;

    #[test]
    fn symbol_reports_its_spelling_at_a_different_token_or_eoi() {
        let mut input = StrInput::new("(");
        let mut tokens = Lexer::new(&mut input);

        let close = CLOSE_PAREN;
        let error = close.apply(&mut tokens).unwrap_err();
        assert_eq!(error.to_string(), "expected ) at line 1, column 1");

        let open = OPEN_PAREN.apply(&mut tokens).unwrap();
        assert_eq!(open, Cursor::default());
        let error = close.apply(&mut tokens).unwrap_err();
        assert_eq!(error.to_string(), "expected ) at line 1, column 2");
    }
}
