//! Reading the .ito text format into syntax structures.

mod lexer;
mod parser;

pub use lexer::{Cursor, LexError};
pub use parser::ParseError;
pub(crate) use parser::parse;
