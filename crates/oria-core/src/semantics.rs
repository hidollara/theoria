//! Name resolution and type checking for Oria syntax.

mod checked;
mod diagnostics;
mod library;
mod resolve;
mod type_check;
mod types;
mod values;

pub use self::checked::{
    CheckedBinding, CheckedBindingBody, CheckedTypeDefinition, ExprKind, LocalBinding,
    MemberDeclaration, MemberId, TypedExpr,
};
pub use self::diagnostics::{CheckError, CheckWarning};
pub use self::library::{CheckedLibrary, check_library};
pub use self::resolve::{BindingType, BindingTypes, ResolveError, resolve_binding_types};
pub use self::types::{Type, TypeDeclaration, TypeId, TypeTarget};
pub use self::values::{
    ValueDeclaration, ValueDefinition, ValueId, ValueReference, Values, resolve_values,
};
