//! The wire facts the WASM client and the server's `/api` seam share. All of
//! them are permanent: a tab from any past build must still send the header the
//! server reads and recognize the status the server answers.

/// The request header naming the WASM build the calling tab booted from.
pub const BUILD_HEADER: &str = "x-jaunder-build";

/// HTTP 412 Precondition Failed: the response, and only this response, that
/// tells a tab its build is outdated.
pub const OUTDATED_STATUS: u16 = 412;

/// The `(name, value)` header a tab sends, or none when the page carries no
/// boot URL (a browser test harness), which the server admits unchecked.
#[must_use]
pub fn build_header(booted_build: Option<&str>) -> Option<(&'static str, &str)> {
    booted_build.map(|build| (BUILD_HEADER, build))
}

/// Whether a server-function response says the calling tab is outdated.
#[must_use]
pub fn is_outdated(status: u16) -> bool {
    status == OUTDATED_STATUS
}

#[cfg(test)]
mod tests {
    use super::{BUILD_HEADER, build_header, is_outdated};

    #[test]
    fn a_tab_names_its_boot_url_and_sends_nothing_without_one() {
        assert_eq!(
            build_header(Some("/assets/csr_bg-abc.wasm")),
            Some((BUILD_HEADER, "/assets/csr_bg-abc.wasm"))
        );
        assert_eq!(build_header(None), None);
    }

    #[test]
    fn only_precondition_failed_means_outdated() {
        assert!(is_outdated(412));
        for status in [200, 400, 401, 403, 404, 409, 500, 503] {
            assert!(!is_outdated(status), "{status}");
        }
    }
}
