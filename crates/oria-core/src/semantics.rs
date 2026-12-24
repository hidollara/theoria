//! The semantic model for Oria and its analysis entry point.

mod analyzer;
mod contract;
mod diagnostics;
mod library;
mod types;
mod values;

pub use self::analyzer::{
    FileAnalysisError, analyze, analyze_from_path, analyze_from_path_with_sources,
    resolve_binding_types, resolve_values,
};
pub use self::contract::{
    ContractBound, ContractDeclaration, ContractEvidence, ContractId, ContractImplementation,
};
pub use self::diagnostics::{CheckError, CheckWarning, ResolveError};
pub use self::library::{
    Binding, BindingBody, BindingType, BindingTypes, ExportedAlias, ExportedValue, Exports,
    ExprKind, Library, LocalBinding, MemberDeclaration, MemberId, TypeDefinition, TypedExpr,
};
pub use self::types::{Type, TypeDeclaration, TypeId, TypeTarget};
pub use self::values::{
    LiteralScope, ValueDeclaration, ValueDefinition, ValueId, ValueReference, Values,
};
