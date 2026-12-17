//! Error reports and the `Private` redaction wrapper.

use std::error::Error;
use std::fmt;

/// Wraps a value so that neither `Display` nor `Debug` shows it.
///
/// Put paths, file names and other user content in `Private` inside error
/// types; reports then print `<private>` for them.
pub struct Private<T>(pub T);

impl<T> fmt::Display for Private<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<private>")
    }
}

impl<T> fmt::Debug for Private<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<private>")
    }
}

impl<T> Error for Private<T> {}

/// Render an error and its sources as `top <- cause <- root` using `Display` only.
#[must_use]
pub fn source_chain(err: &(dyn Error + 'static)) -> String {
    let mut out = err.to_string();
    let mut next = err.source();
    while let Some(cause) = next {
        out.push_str(" <- ");
        out.push_str(&cause.to_string());
        next = cause.source();
    }
    out
}

/// Emit an `error` event for `err` from `source`, with its source chain.
///
/// Only the `Display` text of each error is recorded, never payload content;
/// wrap sensitive values in [`Private`].
pub fn report_error(source: &'static str, err: &(dyn Error + 'static)) {
    let chain = source_chain(err);
    tracing::error!(kind = "error", source, chain = chain.as_str(), "error");
}
