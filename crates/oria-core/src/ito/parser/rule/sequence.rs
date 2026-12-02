use super::{Rule, sealed};
use crate::ito::ParseError;
use crate::ito::lexer::Lexer;

pub struct Then<A, B>(A, B);

pub const fn then<A: Rule, B: Rule>(left: A, right: B) -> Then<A, B> {
    Then(left, right)
}

impl<A: Rule, B: Rule> sealed::Sealed for Then<A, B> {}
impl<A: Rule, B: Rule> Rule for Then<A, B> {
    type Output = (A::Output, B::Output);

    fn apply(&self, tokens: &mut Lexer<'_, '_>) -> Result<Self::Output, ParseError> {
        Ok((self.0.apply(tokens)?, self.1.apply(tokens)?))
    }
}

macro_rules! sequence {
    (@build $last:expr) => { $last };
    (@build $first:expr, $($rest:expr),+) => {
        $crate::ito::parser::rule::sequence::then($first, sequence!(@build $($rest),+))
    };
    (@flatten $tail:ident, [$($values:ident,)*]; $last:expr) => {
        ($($values,)* $tail)
    };
    (@flatten $tuple:ident, [$($values:ident,)*]; $first:expr, $($rest:expr),+) => {{
        let (head, tail) = $tuple;
        sequence!(@flatten tail, [$($values,)* head,]; $($rest),+)
    }};
    ($first:expr, $($rest:expr),+ $(,)?) => {
        $crate::ito::parser::rule::map(sequence!(@build $first, $($rest),+),
            |values| sequence!(@flatten values, []; $first, $($rest),+))
    };
}

pub(crate) use sequence;
