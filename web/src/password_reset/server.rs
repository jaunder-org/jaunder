//! Password-reset vertical — the host-only seam between a reset request and the
//! server that acts on it.

use common::password_reset::PasswordResetIdentifier;

/// The server's side of a reset request, supplied by the composition root
/// (ADR-0016).
pub trait PasswordResetAdmission: Send + Sync {
    /// Takes the request over and returns at once, having done nothing that depends
    /// on whether the identifier names an account. From the moment this returns, the
    /// server owns the work: dropping the request does not cancel it.
    fn admit(&self, identifier: PasswordResetIdentifier);
}
