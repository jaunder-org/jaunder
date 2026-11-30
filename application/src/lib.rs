//! Application decisions, with every effect performed by a shell.
//!
//! Each module decides one workflow. [`Application`] composes them behind one
//! event and one effect type, so a shell drives any module the same way. See
//! docs/adr/drafts/application-core-crate.md.

pub mod feed_publication;

use crux_core::macros::effect;
/// What a shell needs to drive the application, named here so shells depend on
/// this crate alone.
pub use crux_core::{App, Command, Core, Resolvable};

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
    ReadCachedFeed(feed_publication::ReadCachedFeed),
    RenderFeed(feed_publication::RenderFeed),
    AcquireGate(feed_publication::AcquireGate),
    CommitCache(feed_publication::CommitCache),
    CheckGeneration(feed_publication::CheckGeneration),
    Ping(feed_publication::Ping),
    WriteStatus(feed_publication::WriteStatus),
    Record(feed_publication::Record),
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

#[cfg(test)]
mod tests {
    use super::*;
    use feed_publication::{Group, Phase, Row};

    #[test]
    fn a_unit_of_work_runs_until_its_last_effect_is_answered() {
        let core = Core::<Application>::new();
        let group = Group {
            rows: vec![Row {
                id: 1.into(),
                phase: Phase::Publication,
                regeneration_attempts: 0,
                publication_attempts: 0,
            }],
        };
        let mut effects = core.process_event(Event::PublishFeedGroup(group));
        let Some(Effect::ReadPublisher(mut snapshot)) = effects.pop() else {
            unreachable!("the snapshot is read first");
        };
        assert_eq!(core.view(), Progress::Running);
        let mut effects = core
            .resolve(&mut snapshot, Err(feed_publication::Failed))
            .expect("answered once");
        // Fire-and-forget effects and requests arrive in the order decided.
        let Some(Effect::WriteStatus(mut status)) = effects.pop() else {
            unreachable!("the retry is written last");
        };
        assert!(matches!(effects[..], [Effect::Record(_)]));
        assert_eq!(core.view(), Progress::Running);
        let effects = core.resolve(&mut status, Ok(())).expect("answered once");
        assert!(effects.is_empty());
        assert_eq!(core.view(), Progress::Finished);
    }
}
