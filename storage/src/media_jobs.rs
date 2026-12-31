//! The job that removes a deleted Media Record's file, as the delete enqueues it.
//!
//! The payload names the file, not a Media Record or a User: whether the file
//! may go is decided, when the job performs, over every User's records and
//! references.

use common::media::{ContentHash, Filename, MediaRef, MediaSource, path};
use serde::{Deserialize, Serialize};

use crate::job_queue::{Job, NewJob, UnencodableJob, no_secrets};

/// Removes a content-addressed media file once nothing names it.
#[derive(Serialize, Deserialize)]
pub struct MediaReclaim {
    pub source: MediaSource,
    pub sha256: ContentHash,
    pub filename: Filename,
}

impl Job for MediaReclaim {
    const KIND: &'static str = "media.reclaim";
    const VERSION: u16 = 1;

    const SECRETS: fn(&Self) -> Vec<&str> = no_secrets;
}

impl MediaReclaim {
    /// A file has one such job, keyed by its media path, which never expires.
    ///
    /// # Errors
    ///
    /// Returns an error when the job has no JSON form.
    pub fn new_job(&self) -> Result<NewJob, UnencodableJob> {
        let key = path(&self.source, &self.sha256, &self.filename);
        Ok(NewJob::new(self)?.keyed(key))
    }

    /// The file this job removes.
    #[must_use]
    pub fn media(&self) -> MediaRef {
        MediaRef {
            source: self.source,
            sha256: self.sha256.clone(),
            filename: self.filename.clone(),
        }
    }
}

impl From<&MediaRef> for MediaReclaim {
    fn from(media: &MediaRef) -> Self {
        Self {
            source: media.source,
            sha256: media.sha256.clone(),
            filename: media.filename.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use common::test_support::{parse_content_hash, parse_filename};

    use super::*;

    const SHA256: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

    fn media() -> MediaRef {
        MediaRef {
            source: MediaSource::Upload,
            sha256: parse_content_hash(SHA256),
            filename: parse_filename("caf%C3%A9.jpg"),
        }
    }

    #[test]
    fn media_reclaim_kind_and_payload_are_stable() {
        let job = MediaReclaim::from(&media());
        let payload = serde_json::to_string(&job).expect("encode");
        assert_eq!(MediaReclaim::KIND, "media.reclaim");
        assert_eq!(MediaReclaim::VERSION, 1);
        assert_eq!(
            payload,
            format!(r#"{{"source":"upload","sha256":"{SHA256}","filename":"caf%C3%A9.jpg"}}"#)
        );
        let decoded: MediaReclaim = serde_json::from_str(&payload).expect("decode");
        assert_eq!(decoded.media(), media());
    }

    #[test]
    fn a_malformed_stored_file_is_refused() {
        let payload = r#"{"source":"upload","sha256":"not-a-hash","filename":"a.jpg"}"#;
        assert!(serde_json::from_str::<MediaReclaim>(payload).is_err());
        let payload = format!(r#"{{"source":"upload","sha256":"{SHA256}","filename":"../a"}}"#);
        assert!(serde_json::from_str::<MediaReclaim>(&payload).is_err());
    }

    #[test]
    fn a_file_has_one_job_keyed_by_its_path_that_never_expires() {
        let job = MediaReclaim::from(&media()).new_job().expect("job");
        let key = format!("upload/e3/b0/{SHA256}/caf%C3%A9.jpg");
        assert_eq!(job.key_and_expiry(), (Some(key), None));
    }
}
