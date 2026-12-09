//! Name resolution and type checking for Oria syntax.

mod checked;
mod diagnostics;
mod resolve;
mod type_check;
mod types;
mod values;

pub use self::checked::{
    CheckedBinding, CheckedBindingBody, CheckedLibrary, CheckedTypeDefinition, ExprKind,
    LocalBinding, MemberDeclaration, MemberId, TypedExpr,
};
pub use self::diagnostics::{CheckError, CheckWarning};
pub use self::resolve::{BindingType, BindingTypes, ResolveError, resolve_binding_types};
pub use self::types::{Type, TypeDeclaration, TypeId, TypeTarget};
pub use self::values::{
    ValueDeclaration, ValueDefinition, ValueId, ValueReference, Values, resolve_values,
};

/// Analyze a library from its root module and report independent errors.
pub fn analyze(root: &crate::syntax::Module) -> Result<CheckedLibrary, Vec<CheckError>> {
    let module = resolve::resolve_module(root);
    type_check::elaborate(module)
}
