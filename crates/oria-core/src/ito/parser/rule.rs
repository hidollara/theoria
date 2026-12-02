//! Token-level rules and their combinators.

mod choice;
mod list;
mod optional;
mod repeated;
pub(super) mod sequence;
mod symbol;

use super::error::ParseError;
use crate::ito::Cursor;
use crate::ito::lexer::{Lexer, Token};

pub(super) use self::choice::choice;
pub(super) use self::list::list;
pub(super) use self::optional::optional;
pub(super) use self::repeated::repeated;
pub(super) use self::sequence::sequence;
pub(super) use self::symbol::*;

mod sealed {
    pub trait Sealed {}
}

pub(super) trait Rule: sealed::Sealed + Sync {
    type Output;

    fn apply(&self, tokens: &mut Lexer<'_, '_>) -> Result<Self::Output, ParseError>;
}

impl<R: Rule + ?Sized> sealed::Sealed for &R {}
impl<R: Rule + ?Sized> Rule for &R {
    type Output = R::Output;

    fn apply(&self, tokens: &mut Lexer<'_, '_>) -> Result<Self::Output, ParseError> {
        (**self).apply(tokens)
    }
}

pub(super) struct Primitive<T>(fn(&mut Lexer<'_, '_>) -> Result<T, ParseError>);

const fn primitive<T>(read: fn(&mut Lexer<'_, '_>) -> Result<T, ParseError>) -> Primitive<T> {
    Primitive(read)
}

impl<T> sealed::Sealed for Primitive<T> {}
impl<T> Rule for Primitive<T> {
    type Output = T;

    fn apply(&self, tokens: &mut Lexer<'_, '_>) -> Result<T, ParseError> {
        (self.0)(tokens)
    }
}

pub(super) struct Map<R: Rule, T>(R, fn(R::Output) -> T);

pub(super) const fn map<R: Rule, T>(rule: R, convert: fn(R::Output) -> T) -> Map<R, T> {
    Map(rule, convert)
}

impl<R: Rule, T> sealed::Sealed for Map<R, T> {}
impl<R: Rule, T> Rule for Map<R, T> {
    type Output = T;

    fn apply(&self, tokens: &mut Lexer<'_, '_>) -> Result<T, ParseError> {
        self.0.apply(tokens).map(self.1)
    }
}

pub(super) struct TryMap<R: Rule, T>(R, fn(R::Output) -> Result<T, ParseError>);

pub(super) const fn try_map<R: Rule, T>(
    rule: R,
    convert: fn(R::Output) -> Result<T, ParseError>,
) -> TryMap<R, T> {
    TryMap(rule, convert)
}

impl<R: Rule, T> sealed::Sealed for TryMap<R, T> {}
impl<R: Rule, T> Rule for TryMap<R, T> {
    type Output = T;

    fn apply(&self, tokens: &mut Lexer<'_, '_>) -> Result<T, ParseError> {
        self.0.apply(tokens).and_then(self.1)
    }
}

pub(super) struct Expecting<R>(R, &'static str);

pub(super) const fn expecting<R: Rule>(rule: R, description: &'static str) -> Expecting<R> {
    Expecting(rule, description)
}

impl<R: Rule> sealed::Sealed for Expecting<R> {}
impl<R: Rule> Rule for Expecting<R> {
    type Output = R::Output;

    fn apply(&self, tokens: &mut Lexer<'_, '_>) -> Result<Self::Output, ParseError> {
        self.0
            .apply(tokens)
            .map_err(|error| error.expecting(self.1))
    }
}

pub(super) const EOI: Primitive<()> = primitive(|tokens| {
    if let Some(token) = tokens.peek()? {
        return Err(ParseError::expected("end of input", token.cursor()));
    }
    Ok(())
});

/// Match a boundary with no intervening trivia, without consuming the next token.
pub(super) const ADJACENT: Primitive<()> = primitive(|tokens| {
    if tokens.cursor() == tokens.next_start()? {
        Ok(())
    } else {
        Err(ParseError::expected("an adjacent token", tokens.cursor()))
    }
});

pub(super) const WORD: Primitive<(Box<str>, Cursor)> = primitive(|tokens| {
    if !matches!(tokens.peek()?, Some(Token::Word { .. })) {
        return Err(ParseError::expected("a word", tokens.next_start()?));
    }
    let Token::Word { text, start } = tokens.commit() else {
        unreachable!("the peeked token was a word");
    };
    Ok((text.into(), start))
});

pub(super) const QUOTED_TEXT: Primitive<(Box<str>, Cursor)> = primitive(|tokens| {
    if !matches!(tokens.peek()?, Some(Token::String(_))) {
        return Err(ParseError::expected(
            "a string literal",
            tokens.next_start()?,
        ));
    }
    let Token::String(quoted) = tokens.commit() else {
        unreachable!("the peeked token was a string");
    };
    let start = quoted.content_start();
    Ok((quoted.content.into(), start))
});

pub(super) struct Keyword(&'static str);

pub(super) const fn keyword(expected: &'static str) -> Keyword {
    Keyword(expected)
}

impl sealed::Sealed for Keyword {}
impl Rule for Keyword {
    type Output = Cursor;

    fn apply(&self, tokens: &mut Lexer<'_, '_>) -> Result<Cursor, ParseError> {
        let expected = self.0;
        if !matches!(tokens.peek()?, Some(Token::Word { text, .. }) if text == expected) {
            return Err(ParseError::expected(
                format_args!("{expected:?}"),
                tokens.next_start()?,
            ));
        }
        let token = tokens.commit();
        Ok(token.cursor())
    }
}

#[cfg(test)]
mod tests {
    use super::map;
    use super::{
        ADJACENT, CLOSE_ANGLE, CLOSE_BRACE, CLOSE_PAREN, EOI, OPEN_ANGLE, OPEN_PAREN, Rule, WORD,
        choice, keyword, sequence,
    };
    use crate::input::StrInput;
    use crate::ito::Cursor;
    use crate::ito::lexer::Lexer;

    #[test]
    fn a_static_rule_can_reference_itself() {
        static EXPR: &dyn Rule<Output = (Box<str>, Cursor)> = &choice([
            &WORD,
            &map(
                sequence![OPEN_PAREN, &EXPR, CLOSE_PAREN],
                |(_, inner, _)| inner,
            ),
        ]);
        let file = sequence![&EXPR, EOI];

        let parsed = file
            .apply(&mut Lexer::new(&mut StrInput::new("((x))")))
            .unwrap();
        assert_eq!(
            parsed,
            (("x".into(), Cursor::default().advanced("((".chars())), ())
        );
        let error = file
            .apply(&mut Lexer::new(&mut StrInput::new("((x)")))
            .unwrap_err();
        assert_eq!(error.to_string(), "expected ) at line 1, column 5");
    }

    #[test]
    fn a_mismatch_preserves_the_next_tokens_position_and_adjacency() {
        let mut input = StrInput::new("// 幅\r\nname");
        let mut tokens = Lexer::new(&mut input);

        let error = keyword("type").apply(&mut tokens).unwrap_err();
        let crate::ito::ParseError::Unexpected { cursor, .. } = error else {
            panic!("expected a keyword mismatch");
        };
        assert_eq!(tokens.cursor().offset, 0);
        assert_eq!(cursor.offset, "// 幅\r\n".len());
        assert!(ADJACENT.apply(&mut tokens).is_err());
        assert_eq!(
            WORD.apply(&mut tokens).unwrap(),
            (
                "name".into(),
                Cursor::default().advanced("// 幅\r\n".chars())
            )
        );
    }

    #[test]
    fn adjacency_checks_only_the_marked_boundary() {
        let rule = sequence![OPEN_ANGLE, ADJACENT, WORD, CLOSE_ANGLE];
        let parsed = rule
            .apply(&mut Lexer::new(&mut StrInput::new("<Panel >")))
            .unwrap();
        assert_eq!(
            parsed,
            (
                Cursor::default(),
                (),
                ("Panel".into(), Cursor::default().advanced(['<'])),
                Cursor::default().advanced("<Panel ".chars())
            )
        );
        let error = rule
            .apply(&mut Lexer::new(&mut StrInput::new("< Panel>")))
            .unwrap_err();
        assert_eq!(
            error.to_string(),
            "expected an adjacent token at line 1, column 2"
        );
    }

    #[test]
    fn trailing_trivia_separates_the_last_word_from_eoi() {
        let mut input = StrInput::new("x// end");
        let mut tokens = Lexer::new(&mut input);

        assert_eq!(
            sequence![WORD, EOI, EOI].apply(&mut tokens).unwrap(),
            (("x".into(), Cursor::default()), (), ())
        );
        assert_eq!(ADJACENT.apply(&mut tokens).unwrap_err().cursor().offset, 1);
        assert_eq!(
            CLOSE_BRACE.apply(&mut tokens).unwrap_err().cursor().offset,
            7
        );
    }

    #[test]
    fn word_keeps_the_spelling_and_start_regardless_of_identifier_rules() {
        let mut input = StrInput::new("9幅(");
        let mut tokens = Lexer::new(&mut input);

        assert_eq!(
            WORD.apply(&mut tokens).unwrap(),
            ("9幅".into(), Cursor::default())
        );

        let error = WORD.apply(&mut tokens).unwrap_err();
        assert_eq!(error.to_string(), "expected a word at line 1, column 3");
        OPEN_PAREN.apply(&mut tokens).unwrap();
    }

    #[test]
    fn keyword_matches_a_whole_word() {
        let mut input = StrInput::new("typeName");
        let mut tokens = Lexer::new(&mut input);

        let error = keyword("type").apply(&mut tokens).unwrap_err();
        assert_eq!(error.to_string(), r#"expected "type" at line 1, column 1"#);

        let keyword = keyword("typeName").apply(&mut tokens).unwrap();
        assert_eq!(keyword, Cursor::default());
        EOI.apply(&mut tokens).unwrap();
    }
}
