use super::ResolveError;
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
    CannotInferArrayElement {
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
            Self::CannotInferArrayElement { .. } => {
                f.write_str("cannot infer the element type of an empty array")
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
