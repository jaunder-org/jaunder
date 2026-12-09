//! Continuing feed work after a failure: what is reported, and what counts as
//! a confirmed write.

use common::mutation::MutationOutcome;
use host::error::{self, ErrorClass, ErrorKind, SwallowedSource};

/// Reports a storage failure that the next pass recovers from.
pub(super) fn report_storage(context: &'static str, error: &(dyn std::error::Error + 'static)) {
    error::report_swallowed(
        ErrorKind::Storage,
        ErrorClass::Transient,
        context,
        SwallowedSource::Error(error),
    );
}

/// Converts a mutation outcome into its confirmed value for a feed operation.
pub(super) fn require_confirmed_mutation<T>(
    outcome: MutationOutcome<T>,
    operation: &str,
) -> anyhow::Result<T> {
    match outcome {
        MutationOutcome::Confirmed(value) => Ok(value),
        MutationOutcome::CommitIndeterminate(_) => Err(anyhow::anyhow!(
            "{operation} commit acknowledgement was indeterminate"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn confirmed_mutation_outcome_returns_value() {
        assert_eq!(
            require_confirmed_mutation(MutationOutcome::Confirmed("confirmed"), "feed job enqueue")
                .expect("confirmed outcome"),
            "confirmed"
        );
    }

    #[test]
    fn indeterminate_mutation_outcome_preserves_operation_message() {
        let error = require_confirmed_mutation(
            MutationOutcome::CommitIndeterminate(()),
            "feed job enqueue",
        )
        .expect_err("indeterminate outcome");

        assert_eq!(
            error.to_string(),
            "feed job enqueue commit acknowledgement was indeterminate"
        );
    }
}
