use crate::Cursor;
use std::{error::Error, fmt};

#[derive(Debug, PartialEq, Eq)]
pub enum CheckWarning {
    UnreachableBranch { cursor: Option<Cursor> },
}

impl fmt::Display for CheckWarning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnreachableBranch { .. } => f.write_str("unreachable match branch"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CheckError {
    Resolve(ResolveError),
    CannotInferDefinition {
        name: Box<str>,
        cursor: Option<Cursor>,
    },
    CannotInferCycle {
        name: Box<str>,
        cursor: Option<Cursor>,
    },
    NotCallable {
        actual: String,
        cursor: Option<Cursor>,
    },
    UnknownMember {
        owner: String,
        name: Box<str>,
        cursor: Option<Cursor>,
    },
    ArgumentCount {
        expected: usize,
        actual: usize,
        cursor: Option<Cursor>,
    },
    UncoveredMatchInputs {
        inputs: Vec<String>,
        cursor: Option<Cursor>,
    },
    IncompatibleMatchBranch {
        pattern: Vec<String>,
        inputs: Vec<String>,
        cursor: Option<Cursor>,
    },
    TypeMismatch {
        expected: String,
        actual: String,
        cursor: Option<Cursor>,
    },
    DuplicateImplementation {
        contract: Box<str>,
        receiver: String,
        cursor: Option<Cursor>,
    },
    MissingImplementation {
        contract: String,
        receiver: String,
        cursor: Option<Cursor>,
    },
    ImplementationSearchLimit {
        contract: String,
        cursor: Option<Cursor>,
    },
    CyclicImplementation {
        contract: String,
        receiver: String,
        cursor: Option<Cursor>,
    },
    CannotInferContractArguments {
        contract: Box<str>,
        cursor: Option<Cursor>,
    },
    CannotInferArrayElement {
        cursor: Option<Cursor>,
    },
    CannotInferLiteralType {
        cursor: Option<Cursor>,
    },
    LiteralParserRequired {
        ty: String,
        cursor: Option<Cursor>,
    },
    CannotInferParameter {
        name: Box<str>,
        cursor: Option<Cursor>,
    },
    ConflictingParameterRequirements {
        name: Box<str>,
        requirements: Vec<String>,
        cursor: Option<Cursor>,
    },
    CannotInferTypeArgument {
        parameter: Box<str>,
        cursor: Option<Cursor>,
    },
    ConflictingTypeArgument {
        parameter: Box<str>,
        first: String,
        second: String,
        cursor: Option<Cursor>,
    },
    Unsupported {
        construct: &'static str,
        cursor: Option<Cursor>,
    },
}

impl CheckError {
    pub(super) fn needs_expected_type(&self) -> bool {
        matches!(
            self,
            Self::CannotInferArrayElement { .. }
                | Self::CannotInferLiteralType { .. }
                | Self::CannotInferContractArguments { .. }
                | Self::CannotInferParameter { .. }
                | Self::CannotInferTypeArgument { .. }
        )
    }
}

impl fmt::Display for CheckError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Resolve(cause) => cause.fmt(f),
            Self::CannotInferDefinition { name, .. } => {
                write!(f, "cannot infer the type of {name:?}")
            }
            Self::CannotInferCycle { name, .. } => {
                write!(f, "cannot infer the type of {name:?} through a cycle")
            }
            Self::NotCallable { actual, .. } => write!(f, "cannot call a value of type {actual}"),
            Self::UnknownMember { owner, name, .. } => {
                write!(f, "type {owner} has no member {name:?}")
            }
            Self::ArgumentCount {
                expected, actual, ..
            } => {
                write!(f, "expected {expected} arguments, got {actual}")
            }
            Self::UncoveredMatchInputs { inputs, .. } => {
                write!(f, "no branch covers ({})", inputs.join(", "))
            }
            Self::IncompatibleMatchBranch {
                pattern, inputs, ..
            } => write!(
                f,
                "match branch ({}) cannot match inputs ({})",
                pattern.join(", "),
                inputs.join(", ")
            ),
            Self::TypeMismatch {
                expected, actual, ..
            } => {
                write!(f, "expected {expected}, got {actual}")
            }
            Self::DuplicateImplementation {
                contract, receiver, ..
            } => {
                write!(f, "duplicate implementation of {contract} for {receiver}")
            }
            Self::MissingImplementation {
                contract, receiver, ..
            } => {
                write!(f, "{receiver} does not implement {contract}")
            }
            Self::ImplementationSearchLimit { contract, .. } => {
                write!(f, "implementation search limit exceeded for {contract}")
            }
            Self::CyclicImplementation {
                contract, receiver, ..
            } => {
                write!(
                    f,
                    "cyclic implementation requirements for {receiver}: {contract}"
                )
            }
            Self::CannotInferContractArguments { contract, .. } => {
                write!(f, "cannot infer the type arguments of contract {contract}")
            }
            Self::CannotInferArrayElement { .. } => {
                f.write_str("cannot infer the element type of an empty array")
            }
            Self::CannotInferLiteralType { .. } => {
                f.write_str("cannot infer the type of a string literal")
            }
            Self::LiteralParserRequired { ty, .. } => {
                write!(f, "type {ty} has no string literal parser")
            }
            Self::CannotInferParameter { name, .. } => {
                write!(f, "cannot infer the type of parameter {name:?}")
            }
            Self::ConflictingParameterRequirements {
                name, requirements, ..
            } => {
                write!(
                    f,
                    "parameter {name:?} must satisfy {}",
                    requirements.join(" and ")
                )
            }
            Self::CannotInferTypeArgument { parameter, .. } => {
                write!(f, "cannot infer type argument {parameter:?}")
            }
            Self::ConflictingTypeArgument {
                parameter,
                first,
                second,
                ..
            } => {
                write!(
                    f,
                    "conflicting types for {parameter:?}: {first} and {second}"
                )
            }
            Self::Unsupported { construct, .. } => {
                write!(f, "type checking for {construct} is not supported yet")
            }
        }
    }
}

impl Error for CheckError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Resolve(cause) => Some(cause),
            _ => None,
        }
    }
}

impl From<ResolveError> for CheckError {
    fn from(error: ResolveError) -> Self {
        Self::Resolve(error)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResolveError {
    DuplicateImplementationParameter {
        name: Box<str>,
        cursor: Option<Cursor>,
    },
    UnconstrainedImplementationParameter {
        name: Box<str>,
        cursor: Option<Cursor>,
    },
    DuplicateContract {
        name: Box<str>,
        cursor: Option<Cursor>,
    },
    UnknownContract {
        name: Box<str>,
        cursor: Option<Cursor>,
    },
    UnionImplementation {
        cursor: Option<Cursor>,
    },
    InvalidAlias {
        message: Box<str>,
        cursor: Option<Cursor>,
    },
    InvalidExport {
        message: &'static str,
        cursor: Option<Cursor>,
    },
    PrivateName {
        name: Box<str>,
        cursor: Option<Cursor>,
    },
    InvalidParse {
        message: &'static str,
        cursor: Option<Cursor>,
    },
    InvalidDefault {
        message: &'static str,
        cursor: Option<Cursor>,
    },
    InvalidTag {
        message: String,
        cursor: Option<Cursor>,
    },
    DuplicateValue {
        name: Box<str>,
        cursor: Option<Cursor>,
    },
    UnknownValue {
        name: Box<str>,
        cursor: Option<Cursor>,
    },
    DuplicateType {
        name: Box<str>,
        cursor: Option<Cursor>,
    },
    DuplicateMember {
        name: Box<str>,
        cursor: Option<Cursor>,
    },
    UnknownType {
        name: Box<str>,
        cursor: Option<Cursor>,
    },
    TypeArgumentCount {
        name: Box<str>,
        expected: usize,
        actual: usize,
        cursor: Option<Cursor>,
    },
    UnresolvedTypeArgument {
        cursor: Cursor,
    },
    ModuleReference {
        cursor: Option<Cursor>,
    },
    Unsupported {
        construct: &'static str,
        cursor: Option<Cursor>,
    },
}

impl fmt::Display for ResolveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DuplicateImplementationParameter { name, .. } => {
                write!(f, "implementation parameter {name:?} is already declared")
            }
            Self::UnconstrainedImplementationParameter { name, .. } => {
                write!(
                    f,
                    "implementation parameter {name:?} must appear in its receiver or contract arguments"
                )
            }
            Self::DuplicateContract { name, .. } => {
                write!(f, "contract {name:?} is already declared")
            }
            Self::UnknownContract { name, .. } => write!(f, "unknown contract {name:?}"),
            Self::UnionImplementation { .. } => {
                f.write_str("a contract cannot be implemented directly for a union")
            }
            Self::InvalidAlias { message, .. } => f.write_str(message),
            Self::InvalidExport { message, .. } => f.write_str(message),
            Self::PrivateName { name, .. } => write!(f, "name {name:?} is private"),
            Self::InvalidParse { message, .. } => f.write_str(message),
            Self::InvalidDefault { message, .. } => f.write_str(message),
            Self::InvalidTag { message, .. } => f.write_str(message),
            Self::DuplicateValue { name, .. } => write!(f, "value {name:?} is already declared"),
            Self::UnknownValue { name, .. } => write!(f, "unknown value {name:?}"),
            Self::DuplicateType { name, .. } => write!(f, "type {name:?} is already declared"),
            Self::DuplicateMember { name, .. } => write!(f, "member {name:?} is already declared"),
            Self::UnknownType { name, .. } => write!(f, "unknown type {name:?}"),
            Self::UnresolvedTypeArgument { .. } => {
                f.write_str("cannot infer a type argument in a type annotation")
            }
            Self::ModuleReference { .. } => f.write_str("unresolved module reference"),
            Self::Unsupported { construct, .. } => {
                write!(f, "{construct} are not supported yet")
            }
            Self::TypeArgumentCount {
                name,
                expected,
                actual,
                ..
            } => {
                write!(
                    f,
                    "type {name:?} expects {expected} type arguments, got {actual}"
                )
            }
        }
    }
}

impl Error for ResolveError {}
