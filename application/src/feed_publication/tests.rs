use std::collections::VecDeque;

use super::*;
use crate::{Application, Progress};
use crux_core::{Core, Request};

/// Performs each effect by answering it, refusing the step named `fail_at`.
fn drive(fail_at: Option<&str>) -> (Vec<&'static str>, Progress) {
    fn answer<Op>(core: &Core<Application>, mut request: Request<Op>, ok: bool) -> Vec<Effect>
    where
        Op: Operation<Output = Result<(), Failed>>,
    {
        let output = if ok { Ok(()) } else { Err(Failed) };
        core.resolve(&mut request, output)
            .expect("each request is answered once")
            .into_iter()
            .collect()
    }

    let core = Core::<Application>::new();
    let group = Group {
        rows: vec![FeedEventId::from(1), FeedEventId::from(2)],
    };
    let mut queue: VecDeque<Effect> = core
        .process_event(Event::PublishFeedGroup(group))
        .into_iter()
        .collect();
    let mut seen = Vec::new();
    while let Some(effect) = queue.pop_front() {
        let name = match &effect {
            Effect::ReadPublisher(_) => "read publisher",
            Effect::RenderFeed(_) => "render",
            Effect::AcquireGate(_) => "gate",
            Effect::CommitCache(_) => "commit",
            Effect::MarkRegenerated(_) => "mark regenerated",
            Effect::Ping(_) => "ping",
            Effect::RecordPing(_) => "record ping",
            Effect::MarkPinged(_) => "mark pinged",
        };
        seen.push(name);
        let ok = fail_at != Some(name);
        queue.extend(match effect {
            Effect::ReadPublisher(request) => answer(&core, request, ok),
            Effect::RenderFeed(request) => answer(&core, request, ok),
            Effect::AcquireGate(request) => answer(&core, request, ok),
            Effect::CommitCache(request) => answer(&core, request, ok),
            Effect::MarkRegenerated(request) => answer(&core, request, ok),
            Effect::Ping(request) => answer(&core, request, ok),
            Effect::RecordPing(_) => Vec::new(),
            Effect::MarkPinged(request) => answer(&core, request, ok),
        });
    }
    (seen, core.view())
}

const PATH: [&str; 8] = [
    "read publisher",
    "render",
    "gate",
    "commit",
    "mark regenerated",
    "ping",
    "record ping",
    "mark pinged",
];

#[test]
fn a_regenerated_feed_is_committed_behind_the_gate_then_announced() {
    assert_eq!(drive(None), (PATH.to_vec(), Progress::Finished));
}

#[test]
fn a_failed_step_ends_the_group_before_any_later_step() {
    for (index, step) in PATH.iter().enumerate() {
        if *step == "record ping" {
            continue;
        }
        assert_eq!(
            drive(Some(step)),
            (PATH[..=index].to_vec(), Progress::Finished),
            "failing {step}"
        );
    }
}

#[test]
fn a_group_is_running_until_its_first_effect_is_answered() {
    let core = Core::<Application>::new();
    let effects: Vec<_> = core
        .process_event(Event::PublishFeedGroup(Group { rows: Vec::new() }))
        .into_iter()
        .collect();
    assert_eq!(effects.len(), 1);
    assert_eq!(core.view(), Progress::Running);
}
