//! What a kind of job that holds no secret names as its
//! [`SECRETS`](super::Job::SECRETS).

/// No secrets: the [`SECRETS`](super::Job::SECRETS) of every kind of job that
/// holds none.
#[must_use]
pub fn no_secrets<J>(_job: &J) -> Vec<&str> {
    Vec::new()
}
