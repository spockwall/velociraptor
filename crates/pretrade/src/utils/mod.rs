//! Helpers shared by the config structs.
//!
//! - [`validate`] — the [`Validate`] trait
//! - [`checks`]   — the range checks its implementations are built from

pub mod checks;
pub mod validate;

pub use validate::Validate;

/// True when `list` is unset or names `value` (case-insensitive).
pub(crate) fn listed(list: &Option<Vec<String>>, value: &str) -> bool {
    list.as_ref()
        .is_none_or(|l| l.iter().any(|v| v.eq_ignore_ascii_case(value)))
}
