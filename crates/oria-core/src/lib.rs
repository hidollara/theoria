mod input;
mod ito;
pub mod semantics;
pub mod syntax;

use self::input::{ReaderInput, StrInput};
use self::syntax::Module;
use std::io::BufRead;

pub use self::ito::{Cursor, LexError, ParseError};

/// Parse a complete .ito module from buffered UTF-8 input.
pub fn parse<R: BufRead>(reader: R) -> Result<Module, ParseError> {
    ito::parse(ReaderInput::new(reader))
}

/// Parse a complete .ito module, scanning the supplied text directly.
pub fn parse_from_str(text: &str) -> Result<Module, ParseError> {
    ito::parse(StrInput::new(text))
}
