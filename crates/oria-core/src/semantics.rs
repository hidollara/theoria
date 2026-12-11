//! The semantic model for Oria and its analysis entry point.

mod analyzer;
mod diagnostics;
mod library;
mod types;
mod values;

pub use self::analyzer::{analyze, resolve_binding_types, resolve_values};
pub use self::diagnostics::{CheckError, CheckWarning, ResolveError};
pub use self::library::{
    Binding, BindingBody, BindingType, BindingTypes, ExportedValue, Exports, ExprKind, Library,
    LocalBinding, MemberDeclaration, MemberId, TypeDefinition, TypedExpr,
};
pub use self::types::{Type, TypeDeclaration, TypeId, TypeTarget};
pub use self::values::{ValueDeclaration, ValueDefinition, ValueId, ValueReference, Values};
