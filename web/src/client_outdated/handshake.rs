//! The wire facts the WASM client and the server's `/api` seam share.

/// The request header naming the WASM build the calling tab booted from.
pub const BUILD_HEADER: &str = "x-jaunder-build";

/// HTTP 412 Precondition Failed: the response, and only this response, that
/// tells a tab its build is outdated. Permanent, because outdated clients must
/// recognize it.
pub const OUTDATED_STATUS: u16 = 412;

/// Whether a server-function response says the calling tab is outdated.
#[must_use]
pub fn is_outdated(status: u16) -> bool {
    status == OUTDATED_STATUS
}

#[cfg(test)]
mod tests {
    use super::is_outdated;

    #[test]
    fn only_precondition_failed_means_outdated() {
        assert!(is_outdated(412));
        for status in [200, 400, 401, 403, 404, 409, 500, 503] {
            assert!(!is_outdated(status), "{status}");
        }
    }
}
