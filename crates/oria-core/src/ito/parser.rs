//! Parsing tokens into syntax, without name resolution or type checking.

mod attribute;
mod error;
mod expr;
mod identifier;
mod module;
mod rule;
mod types;
mod util;

use super::lexer::Lexer;
use crate::input::Input;
use crate::syntax::Module;

use self::rule::{EOI, Rule, map, sequence};

pub use self::error::ParseError;

static FILE: &dyn Rule<Output = Module> = &map(sequence![&module::BODY, EOI], |(body, ())| body);

pub(crate) fn parse<'s>(mut input: impl Input<'s>) -> Result<Module, ParseError> {
    FILE.apply(&mut Lexer::new(&mut input))
}
