mod imports;
mod name_resolver;
mod type_checker;

pub use self::imports::{FileAnalysisError, analyze_from_path, analyze_from_path_with_sources};
pub use self::name_resolver::{resolve_binding_types, resolve_values};
use super::{CheckError, Library, TypeId, ValueId};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Definition {
    Binding(ValueId),
    Type(TypeId),
}

/// Analyze a library from its root module and report independent errors.
/// Use [analyze_from_path] when the root contains external module declarations.
pub fn analyze(root: &crate::syntax::Module) -> Result<Library, Vec<CheckError>> {
    let module = name_resolver::resolve_module(root);
    type_checker::elaborate(module)
}
