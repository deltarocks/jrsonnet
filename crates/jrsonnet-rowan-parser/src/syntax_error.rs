use std::fmt;

use rowan::TextRange;

use crate::{SyntaxKind, token_set::SyntaxKindSet};

#[derive(Clone, Debug)]
pub enum SyntaxError {
	Unexpected {
		expected: ExpectedSyntax,
		found: SyntaxKind,
	},
	Missing {
		expected: ExpectedSyntax,
	},
	Custom {
		error: String,
	},
	Hint {
		error: String,
	},
}
impl fmt::Display for SyntaxError {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		match self {
			SyntaxError::Unexpected { expected, found } => {
				write!(f, "unexpected {found:?}, expecting {expected}")
			}
			SyntaxError::Missing { expected } => write!(f, "missing {expected}"),
			SyntaxError::Custom { error } | SyntaxError::Hint { error } => write!(f, "{error}"),
		}
	}
}

#[derive(Debug)]
pub struct LocatedSyntaxError {
	pub error: SyntaxError,
	pub range: TextRange,
}

#[derive(Clone, Debug, Copy)]
pub enum ExpectedSyntax {
	Named(&'static str),
	Unnamed(SyntaxKindSet),
}
impl fmt::Display for ExpectedSyntax {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		match self {
			Self::Named(name) => write!(f, "{name}"),
			Self::Unnamed(set) => write!(f, "{set}"),
		}
	}
}
