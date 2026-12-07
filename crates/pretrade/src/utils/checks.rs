//! Range checks shared by the [`Validate`](super::Validate) implementations.
//! `at` is the YAML path of the struct being checked and `name` the field,
//! so an error names the offending key.

/// `at.name` must be a finite number that is not below zero, when set.
pub fn non_negative(at: &str, name: &str, v: Option<f64>) -> Result<(), String> {
    match v {
        Some(x) if !x.is_finite() || x < 0.0 => Err(format!(
            "{at}.{name}: must be a non-negative number, got {x}"
        )),
        _ => Ok(()),
    }
}

/// `lo` must not be above `hi`, when both are set.
pub fn ordered(
    at: &str,
    lo_name: &str,
    lo: Option<f64>,
    hi_name: &str,
    hi: Option<f64>,
) -> Result<(), String> {
    match (lo, hi) {
        (Some(l), Some(h)) if l > h => Err(format!("{at}: {lo_name} {l} is above {hi_name} {h}")),
        _ => Ok(()),
    }
}

/// Every entry of the list `at.name` must be in `allowed` (case-insensitive).
pub fn one_of(
    at: &str,
    name: &str,
    got: &Option<Vec<String>>,
    allowed: &[&str],
) -> Result<(), String> {
    for v in got.iter().flatten() {
        if !allowed.contains(&v.to_lowercase().as_str()) {
            return Err(format!(
                "{at}.{name}: unknown value {v:?} (expected any of {allowed:?})"
            ));
        }
    }
    Ok(())
}
