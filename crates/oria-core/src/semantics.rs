//! Name resolution and type checking for Oria syntax.

mod check;
mod resolve;
mod types;
mod values;

pub use self::check::{
    CheckError, CheckWarning, CheckedBinding, CheckedBindingBody, CheckedLibrary,
    CheckedTypeDefinition, ExprKind, LocalBinding, MemberDeclaration, MemberId, TypedExpr,
    check_library,
};
pub use self::resolve::{BindingType, BindingTypes, ResolveError, resolve_binding_types};
pub use self::types::{MatchType, Type, TypeDeclaration, TypeId, TypeTarget};
pub use self::values::{
    ValueDeclaration, ValueDefinition, ValueId, ValueReference, Values, resolve_values,
};
