//! Application decisions, with every effect performed elsewhere.
//!
//! Each module decides one workflow. Its items are used qualified by the module's
//! name, so they are named for their role and the same role has the same name in
//! every module. One that waits on effects has an `Operations` trait, which
//! `server` implements, and a `run` that drives them. One that only decides has a
//! `decide`.
//!
//! See docs/adr/drafts/application-core-crate.md.

pub mod feed_publication;
