//! jq-inspired queries over the format-neutral tree.

pub mod eval;
pub mod print;

pub use eval::{Program, QueryError, Step, eval, parse};
