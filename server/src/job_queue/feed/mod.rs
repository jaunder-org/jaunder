//! The handlers of the jobs that keep syndication feeds current and announce them
//! to a `WebSub` hub.
//!
//! A regeneration renders a feed from one publisher snapshot, then commits it,
//! fenced by the snapshot's generation, and enqueues the feed's publication in the
//! same short write scope. A publication announces the cached feed. Each takes
//! the publisher gate after its reads and before any transaction of its own, the
//! gate's lock order (ADR-0173), and holds it through the commit or the ping it
//! guards.

mod publication;
mod regeneration;
mod steps;

pub use publication::PublicationHandler;
pub use regeneration::RegenerationHandler;

#[cfg(test)]
mod fixture;
