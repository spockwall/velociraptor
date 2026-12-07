//! [`Validate`], implemented by every struct of `pretrade.yaml`.

/// Semantic validation of one section of `pretrade.yaml`.
///
/// Deserialisation already rejects unknown keys and wrong types. `Validate`
/// covers what the types cannot express: value ranges, orderings between
/// fields, and the allowed members of a list.
///
/// Every struct of the schema implements it. An implementation checks its
/// own fields and calls `validate` on the structs it contains, so one call
/// on the document root ([`PretradeConfig`](crate::PretradeConfig)) covers
/// the whole file. [`PretradeConfig::from_yaml`](crate::PretradeConfig::from_yaml)
/// makes that call, so a config obtained through it is always valid.
///
/// # Example
///
/// ```
/// use pretrade::{PretradeLimits, Validate};
///
/// let limits = PretradeLimits {
///     min_qty: Some(10.0),
///     max_qty: Some(5.0),
///     ..Default::default()
/// };
/// let err = limits.validate("exchanges.polymarket.default").unwrap_err();
/// assert!(err.starts_with("exchanges.polymarket.default"));
/// ```
pub trait Validate {
    /// Check `self` and everything nested in it.
    ///
    /// # Arguments
    ///
    /// * `at` - the YAML path of `self`, e.g. `exchanges.polymarket.default`;
    ///   `""` for the document root. It prefixes every error message.
    ///
    /// # Errors
    ///
    /// Returns the first violation found, as a message that starts with the
    /// path of the offending key, e.g.
    /// `exchanges.polymarket.default.max_qty: must be a non-negative number, got -1`.
    fn validate(&self, at: &str) -> Result<(), String>;
}
