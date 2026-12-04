//! Name resolution and type checking for Oria syntax.

mod diagnostics;
mod library;
mod resolve;
mod typed;
mod types;
mod typing;
mod values;

pub use self::diagnostics::{CheckError, CheckWarning};
pub use self::library::{CheckedLibrary, check_library};
pub use self::resolve::{BindingType, BindingTypes, ResolveError, resolve_binding_types};
pub use self::typed::{
    CheckedBinding, CheckedBindingBody, CheckedTypeDefinition, ExprKind, LocalBinding,
    MemberDeclaration, MemberId, TypedExpr,
};
pub use self::types::{MatchType, Type, TypeDeclaration, TypeId, TypeTarget};
pub use self::values::{
    ValueDeclaration, ValueDefinition, ValueId, ValueReference, Values, resolve_values,
};
