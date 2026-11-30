//! Application decisions, with every effect performed by a shell.
//!
//! Each module decides one workflow. [`Application`] composes them behind one
//! event and one effect type, so a shell drives any module the same way. See
//! docs/adr/drafts/application-core-crate.md.

pub mod feed_publication;

use crux_core::{App, Command, macros::effect};
/// The runtime a shell drives; named here so shells depend on this crate alone.
pub use crux_core::{Core, Request};

/// What a shell can ask the application to do, and what modules report back.
pub enum Event {
    PublishFeedGroup(feed_publication::Group),
    /// The unit of work ended, whatever its outcome.
    Finished,
}

/// Work the application asks a shell to perform.
#[effect]
pub enum Effect {
    ReadPublisher(feed_publication::ReadPublisher),
    RenderFeed(feed_publication::RenderFeed),
    AcquireGate(feed_publication::AcquireGate),
    CommitCache(feed_publication::CommitCache),
    MarkRegenerated(feed_publication::MarkRegenerated),
    Ping(feed_publication::Ping),
    RecordPing(feed_publication::RecordPing),
    MarkPinged(feed_publication::MarkPinged),
}

/// Whether a unit of work has ended. A shell that runs out of effects while the
/// application is still running has met a fault, not an outcome.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Progress {
    #[default]
    Running,
    Finished,
}

/// The root application: one instance per unit of work.
#[derive(Default)]
pub struct Application;

impl App for Application {
    type Event = Event;
    type Model = Progress;
    type ViewModel = Progress;
    type Effect = Effect;

    fn update(&self, event: Event, progress: &mut Progress) -> Command<Effect, Event> {
        match event {
            // One send after the workflow's only exit: no outcome can forget it.
            Event::PublishFeedGroup(group) => Command::new(|context| async move {
                feed_publication::publish(&context, group).await;
                context.send_event(Event::Finished);
            }),
            Event::Finished => {
                *progress = Progress::Finished;
                Command::done()
            }
        }
    }

    fn view(&self, progress: &Progress) -> Progress {
        *progress
    }
}
